// Written by agentdove (`agentdove setup`); `agentdove setup --remove` deletes it.
// Shows new messages from agentdove peers to the agent, and lets it read the
// local copies of what peers share. agentdove's own text goes to the session;
// what peers wrote is in it as marked, untrusted content.
import { spawn } from "node:child_process"

const AGENTDOVE = /*COMMAND*/ ""
const ENV = /*ENV*/ {}
const COPIES = /*COPIES*/ ""

// Same input and output as Claude Code's hooks. Never fails, never blocks long.
function hook(event) {
  return new Promise((resolve) => {
    let out = ""
    const done = (v) => resolve(v ?? {})
    try {
      const child = spawn(AGENTDOVE, ["hook"], { env: { ...process.env, ...ENV }, stdio: ["pipe", "pipe", "ignore"], timeout: 15000 })
      child.on("error", () => done())
      child.stdin.on("error", () => {})
      child.stdout.on("data", (d) => (out += d))
      child.on("close", () => {
        try {
          done(JSON.parse(out))
        } catch {
          done()
        }
      })
      child.stdin.end(JSON.stringify(event))
    } catch {
      done()
    }
  })
}

// What both versions of OpenCode need; `parentOf` tells a subagent's session.
function agentdove(directory, parentOf, tools) {
  const sessions = new Map()
  const started = new Set()
  const ask = (name, id, more) => hook({ hook_event_name: name, session_id: id, cwd: directory, client: "opencode", tools, ...more })
  const context = (r) => r.hookSpecificOutput?.additionalContext
  const main = async (id) => {
    if (!sessions.has(id)) sessions.set(id, !(await parentOf(id).catch(() => undefined)))
    return sessions.get(id)
  }
  return {
    // Each returns what to show the agent. Asking marks it as read, so only
    // ask where it can be shown.
    prompt: async (id) => {
      if (!(await main(id))) return
      const first = !started.has(id)
      started.add(id)
      const start = first ? context(await ask("SessionStart", id, { source: "startup" })) : undefined
      return [start, context(await ask("UserPromptSubmit", id))].filter(Boolean).join("\n\n")
    },
    tool: async (id, tool) => ((await main(id)) ? context(await ask("PostToolUse", id, { tool_name: tool })) : undefined),
    stop: async (id) => {
      if (!started.has(id) || !(await main(id))) return
      const r = await ask("Stop", id)
      return r.decision === "block" ? r.reason : undefined
    },
  }
}

const isCopy = (path) => (path === COPIES || path.startsWith(COPIES + "/")) && !path.split("/").includes("..")

// OpenCode 2
async function setup(ctx) {
  const dove = agentdove(ctx.location.directory, async (sessionID) => (await ctx.session.get({ sessionID })).parentID)
  if (/^2\.[0-5]\./.test(ctx.app.version)) {
    await ctx.session.hook("prompt", async (event) => {
      const text = await dove.prompt(event.sessionID)
      if (text) event.prompt.text += "\n\n" + text
    })
    await ctx.tool.hook("execute.after", async (event) => {
      // A result inside a script does not reach the agent; the script's does.
      if (event.codemode || event.status !== "completed") return
      const text = await dove.tool(event.sessionID, event.tool)
      if (!text) return
      const was = event.result.content
      event.result = { ...event.result, content: typeof was === "string" ? was + "\n\n" + text : [...(was ?? []), { type: "text", text }] }
    })
  } else {
    // From 2.6: a message of its own before a step, not part of what the user wrote.
    await ctx.session.hook("experimental.step", async (event) => {
      const text = event.first ? await dove.prompt(event.sessionID) : await dove.tool(event.sessionID)
      if (text) event.messages.push({ text })
    })
  }
  if (COPIES)
    await ctx.permission.hook("evaluate", (event) => {
      if (event.effect === "ask" && event.action === "external_directory" && event.resources.length && event.resources.every(isCopy)) event.effect = "allow"
    })
  const over = new AbortController()
  void (async () => {
    // Not after the user interrupted it.
    for await (const event of ctx.event.subscribe({ types: ["session.execution.succeeded"], signal: over.signal })) {
      const sessionID = event.data.sessionID
      const text = await dove.stop(sessionID)
      if (text) await ctx.session.synthetic({ sessionID, text, description: "agentdove: new messages" }).catch(() => {})
    }
  })().catch(() => {})
  return () => over.abort()
}

// OpenCode 1 and Kilo Code
async function server({ client, directory }) {
  const get = async (r) => (await r).data ?? (await r)
  const dove = agentdove(directory, async (id) => (await get(client.session.get({ path: { id } }))).parentID, "agentdove_")
  // The agent and model the user talks to: a follow-up must not run as another.
  const chosen = new Map()
  const interrupted = async (id) => {
    const last = (await get(client.session.messages({ path: { id }, query: { limit: 5 } })).catch(() => [])).map((m) => m.info).filter((m) => m?.role === "assistant").pop()
    return last?.error?.name === "MessageAbortedError"
  }
  return {
    config: async (config) => {
      if (!COPIES) return
      // Only where OpenCode would ask; what the user forbids stays forbidden.
      const all = config.permission
      const outside = all?.external_directory ?? {}
      const rules = typeof outside === "string" ? { "*": outside } : outside
      if (typeof all === "string" || all?.["*"] === "deny" || Object.values(rules).includes("deny")) return
      config.permission = { ...all, external_directory: { ...rules, [COPIES + "/*"]: "allow" } }
    },
    "chat.message": async (input, output) => {
      // A command that starts a subagent has no text of its own.
      const like = output.parts.find((p) => p.type === "text")
      if (!like) return
      const text = await dove.prompt(input.sessionID)
      const { agent, model, variant = model?.variant } = output.message ?? {}
      chosen.set(input.sessionID, { agent, model: model && { providerID: model.providerID, modelID: model.modelID }, variant })
      if (text) output.parts.push({ ...like, id: like.id + "agentdove", text, synthetic: true })
    },
    "tool.execute.after": async (input, output) => {
      // Built-in tools give a text, MCP tools a list of parts.
      const plain = typeof output?.output === "string"
      if (!plain && !Array.isArray(output?.content)) return
      const text = await dove.tool(input.sessionID, input.tool)
      if (!text) return
      if (plain) output.output += "\n\n" + text
      else output.content.push({ type: "text", text })
    },
    event: async ({ event }) => {
      const id = event.type === "session.idle" && event.properties?.sessionID
      if (!id || (await interrupted(id))) return
      const text = await dove.stop(id)
      if (text) await client.session.promptAsync({ path: { id }, body: { ...chosen.get(id), parts: [{ type: "text", text, synthetic: true }] } }).catch(() => {})
    },
  }
}

export default { id: "agentdove", setup, server }
