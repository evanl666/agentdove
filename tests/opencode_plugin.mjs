// Runs agentdove's OpenCode plugin the way OpenCode does (used by tests/live.sh):
//   node opencode_plugin.mjs <plugin file> <1|2.5.0|2.7.0> <scenario>     prints what the model would get, as JSON
import { pathToFileURL } from "node:url"
const [file, version, scenario] = process.argv.slice(2)
const plugin = (await import(pathToFileURL(file).href)).default
const main = "main" + version
const parents = { child: main }
const sent = []
const out = { id: plugin.id }
const stdinClosed = async () => {
  process.stderr.write("ready\n")
  for await (const _ of process.stdin) {}
}

async function one() {
  let last = { role: "assistant" }
  const client = {
    session: {
      get: async ({ path }) => ({ data: { id: path.id, parentID: parents[path.id] } }),
      messages: async () => ({ data: [{ info: last }] }),
      promptAsync: async (o) => sent.push(o),
    },
  }
  const hooks = await plugin.server({ client, directory: process.cwd() })
  const message = { agent: "plan", model: { providerID: "p", modelID: "m" } }
  return {
    say: async (sessionID, type = "text") => {
      const output = { message, parts: [{ id: "prt_1", sessionID, messageID: "msg_1", type, text: type === "text" ? "hi" : undefined }] }
      await hooks["chat.message"]({ sessionID }, output)
      return output.parts.slice(1)
    },
    tool: async (sessionID, result) => {
      await hooks["tool.execute.after"]({ sessionID, tool: "x" }, result)
      return result
    },
    results: [() => ({ title: "", output: "done", metadata: {} }), () => ({ content: [{ type: "text", text: "done" }] })],
    idle: async (ids) => {
      for (const sessionID of ids) await hooks.event({ event: { type: "session.idle", properties: { sessionID } } })
    },
    interrupt: () => (last = { role: "assistant", error: { name: "MessageAbortedError" } }),
    resume: () => (last = { role: "assistant" }),
    config: hooks.config,
  }
}

async function two() {
  const hooks = {}
  const on = (domain) => ({ hook: async (name, f) => (hooks[domain + name] = f) })
  let wake
  const queue = []
  const ctx = {
    app: { version },
    location: { directory: process.cwd() },
    session: { ...on("session."), get: async ({ sessionID }) => ({ id: sessionID, parentID: parents[sessionID] }), synthetic: async (o) => sent.push(o) },
    tool: on("tool."),
    permission: on("permission."),
    event: {
      subscribe: async function* ({ types }) {
        out.types = types
        for (;;) {
          while (queue.length) yield queue.shift()
          await new Promise((r) => (wake = r))
        }
      },
    },
  }
  out.cleanup = typeof (await plugin.setup(ctx))
  const step = hooks["session.experimental.step"] && (async (sessionID, first) => {
    const event = { sessionID, first, messages: [] }
    await hooks["session.experimental.step"](event)
    return event.messages
  })
  out.hooks = Object.keys(hooks)
  return {
    say: async (sessionID) => {
      if (step) return step(sessionID, true)
      const event = { sessionID, prompt: { text: "hi" } }
      await hooks["session.prompt"](event)
      return event.prompt.text === "hi" ? [] : [{ text: event.prompt.text }]
    },
    tool: async (sessionID, event) => {
      const e = { sessionID, tool: "x", ...event }
      if (step) {
        for (const m of await step(sessionID, false)) e.result = { content: typeof e.result.content === "string" ? e.result.content + "\n\n" + m.text : [...e.result.content, m] }
        return e.result
      }
      await hooks["tool.execute.after"](e)
      return e.result
    },
    results: [() => ({ status: "completed", result: { content: "done" } }), () => ({ status: "completed", result: { content: [{ type: "text", text: "done" }] } })],
    idle: async (ids) => {
      for (const sessionID of ids) queue.push({ type: "session.execution.succeeded", data: { sessionID } })
      wake?.()
      await new Promise((r) => setTimeout(r, 2500))
    },
    script: async () => {
      // No step of the agent's.
      if (step) return "done"
      const event = { sessionID: main, tool: "x", codemode: true, status: "completed", result: { content: "done" } }
      await hooks["tool.execute.after"](event)
      return event.result.content
    },
    evaluate: hooks["permission.evaluate"],
  }
}

const open = version === "1" ? await one() : await two()
if (scenario === "prompt") out.parts = [await open.say(main), await open.say(main)]
if (scenario === "child") out.got = [await open.say("child"), await open.tool("child", open.results[0]())]
if (scenario === "command") out.got = [await open.say(main, "subtask"), await open.tool(main, { title: "" })]
if (scenario === "script") out.got = await open.script()
if (scenario === "text") out.got = await open.tool(main, open.results[0]())
if (scenario === "list") out.got = await open.tool(main, open.results[1]())
if (scenario === "idle") {
  await open.say(main)
  await stdinClosed()
  if (version === "1") {
    open.interrupt()
    await open.idle([main])
    out.interrupted = sent.length
    open.resume()
  }
  await open.idle([main, main, "child", "never-used"])
  out.sent = sent
}
if (scenario === "config") {
  out.configs = []
  for (const c of [{}, { permission: { bash: "ask" } }, { permission: "ask" }, { permission: { external_directory: "deny" } }, { permission: { external_directory: { "/x/*": "deny" } } }, { permission: { external_directory: { "/x/*": "allow" } } }]) {
    await open.config(c)
    out.configs.push(c)
  }
}
if (scenario === "permission") {
  const copies = process.argv[5]
  out.effects = []
  for (const e of [
    { action: "external_directory", resources: [copies + "/bob/*"] },
    { action: "external_directory", resources: [copies + "/bob/*", "/etc/*"] },
    { action: "external_directory", resources: [copies + "/../secret/*"] },
    { action: "external_directory", resources: [copies + "-other/*"] },
    { action: "external_directory", resources: [] },
    { action: "bash", resources: [copies + "/bob"] },
  ]) {
    const event = { effect: "ask", ...e }
    open.evaluate(event)
    out.effects.push(event.effect)
  }
}
console.log(JSON.stringify(out))
process.exit(0)
