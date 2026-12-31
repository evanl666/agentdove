//! `agentdove ui`: a terminal dashboard for the decisions that are yours
//! (access requests, task requests), who can access what, peers, tasks and
//! invites. It runs in your terminal only: no network listener, no token.
//!
//! Text written by peers (reasons, task text, names of things) is shown as
//! such and stripped of control characters, so it cannot move the cursor or
//! change the terminal. Anything that gives a peer more (access, a task for
//! your agents) asks for confirmation, saying what it does.

use std::time::{Duration, Instant};

use agentdove::{
    config::Paths,
    ipc::{self, Ctl},
    proto::{Mode, clean_text},
    setup,
};
use anyhow::{Result, bail};
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style, Stylize},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap},
};
use serde_json::Value;

const REFRESH: Duration = Duration::from_secs(3);
const CALL_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Review,
    Access,
    Peers,
    Tasks,
    Invites,
}

const TABS: [Tab; 5] = [Tab::Review, Tab::Access, Tab::Peers, Tab::Tasks, Tab::Invites];

impl Tab {
    fn index(self) -> usize {
        TABS.iter().position(|t| *t == self).unwrap_or(0)
    }
}

/// What the owner may do, each mapped to one daemon call.
#[derive(Clone)]
enum Action {
    Approve { id: String, mode: Mode },
    Deny { id: String },
    Accept { id: String },
    Decline { id: String },
    Revoke { id: String },
    RemovePeer { peer: String },
    RemoveInvite { id: String },
}

struct Confirm {
    lines: Vec<Line<'static>>,
    action: Action,
}

#[derive(Default)]
struct Data {
    status: Value,
    requests: Vec<Value>,
    pending_tasks: Vec<Value>,
    grants: Value,
    shares: Vec<Value>,
    peers: Vec<Value>,
    tasks: Vec<Value>,
    invites: Vec<Value>,
}

struct App {
    paths: Paths,
    tab: Tab,
    selected: [usize; 5],
    data: Data,
    message: String,
    confirm: Option<Confirm>,
    last_refresh: Option<Instant>,
}

/// Peer-written or otherwise untrusted text, made safe to print.
fn safe(v: &Value, max: usize) -> String {
    clean_text(v.as_str().unwrap_or(""), max)
}

fn one_line(v: &Value, max: usize) -> String {
    safe(v, max).replace(['\n', '\r', '\t'], " ")
}

fn ago(t: &Value) -> String {
    let Some(t) = t.as_i64() else { return "never".into() };
    let d = (agentdove::store::now() - t).max(0);
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", d / 60),
        3600..=86399 => format!("{}h ago", d / 3600),
        _ => format!("{}d ago", d / 86400),
    }
}

fn until(t: &Value) -> String {
    match t.as_i64() {
        Some(t) => format!(", until {}", agentdove::store::day(t)),
        None => String::new(),
    }
}

pub async fn run(paths: Paths) -> Result<()> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("`{} ui` needs an interactive terminal (see `{} --help` for the plain commands)", setup::cli(), setup::cli());
    }
    // Starts the daemon if needed before the screen is taken over.
    ipc::call_auto(&paths, &Ctl::Status).await?;
    let mut terminal = ratatui::init();
    let mut app = App {
        paths,
        tab: Tab::Review,
        selected: [0; 5],
        data: Data::default(),
        message: String::new(),
        confirm: None,
        last_refresh: None,
    };
    let result = app.run(&mut terminal).await;
    ratatui::restore();
    result
}

impl App {
    async fn call(&self, ctl: Ctl) -> Result<Value> {
        match tokio::time::timeout(CALL_TIMEOUT, ipc::call(&self.paths, &ctl)).await {
            Ok(r) => r,
            Err(_) => bail!("agentdove did not answer in time"),
        }
    }

    async fn refresh(&mut self) {
        let mut d = Data::default();
        let mut err = None;
        let mut take = |r: Result<Value>| match r {
            Ok(v) => v,
            Err(e) => {
                err.get_or_insert_with(|| format!("{e:#}"));
                Value::Null
            }
        };
        d.status = take(self.call(Ctl::Status).await);
        let req = take(self.call(Ctl::Requests { all: false }).await);
        d.requests = req["incoming"].as_array().cloned().unwrap_or_default();
        let pending = take(self.call(Ctl::Tasks { peer: None, all: false, for_agent: false, pending: true }).await);
        d.pending_tasks = pending["tasks"].as_array().cloned().unwrap_or_default();
        d.grants = take(self.call(Ctl::Grants).await);
        d.shares = take(self.call(Ctl::MyShares).await).as_array().cloned().unwrap_or_default();
        d.peers = take(self.call(Ctl::Peers).await).as_array().cloned().unwrap_or_default();
        let tasks = take(self.call(Ctl::Tasks { peer: None, all: false, for_agent: false, pending: false }).await);
        d.tasks = tasks["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| !(t["direction"] == "received" && t["status"] == "pending"))
            .cloned()
            .collect();
        d.invites = take(self.call(Ctl::Invites).await).as_array().cloned().unwrap_or_default();
        self.data = d;
        if let Some(e) = err {
            self.message = clean_text(&e, 200);
        }
        self.last_refresh = Some(Instant::now());
        for t in TABS {
            let n = self.len(t);
            let s = &mut self.selected[t.index()];
            *s = (*s).min(n.saturating_sub(1));
        }
    }

    async fn run(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        loop {
            if self.last_refresh.is_none_or(|t| t.elapsed() >= REFRESH) {
                self.refresh().await;
            }
            terminal.draw(|f| self.draw(f))?;
            if !event::poll(Duration::from_millis(250))? {
                continue;
            }
            let Event::Key(key) = event::read()? else { continue };
            if key.kind != KeyEventKind::Press {
                continue;
            }
            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                return Ok(());
            }
            if let Some(c) = self.confirm.take() {
                if matches!(key.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                    self.perform(c.action).await;
                } else {
                    self.message = "Cancelled.".into();
                }
                continue;
            }
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Char(c @ '1'..='5') => self.tab = TABS[(c as u8 - b'1') as usize],
                KeyCode::Tab | KeyCode::Right => self.tab = TABS[(self.tab.index() + 1) % TABS.len()],
                KeyCode::BackTab | KeyCode::Left => self.tab = TABS[(self.tab.index() + TABS.len() - 1) % TABS.len()],
                KeyCode::Down | KeyCode::Char('j') => self.step(1),
                KeyCode::Up | KeyCode::Char('k') => self.step(-1),
                KeyCode::Char('g') => self.last_refresh = None,
                KeyCode::Char(c) => self.key(c),
                _ => {}
            }
        }
    }

    fn len(&self, tab: Tab) -> usize {
        match tab {
            Tab::Review => self.data.requests.len() + self.data.pending_tasks.len(),
            Tab::Access => self.grants_issued().len(),
            Tab::Peers => self.data.peers.len(),
            Tab::Tasks => self.data.tasks.len(),
            Tab::Invites => self.data.invites.len(),
        }
    }

    fn step(&mut self, d: i64) {
        let n = self.len(self.tab) as i64;
        let s = &mut self.selected[self.tab.index()];
        if n > 0 {
            *s = ((*s as i64 + d).rem_euclid(n)) as usize;
        }
    }

    fn sel(&self) -> usize {
        self.selected[self.tab.index()]
    }

    fn grants_issued(&self) -> Vec<Value> {
        self.data.grants["issued"].as_array().cloned().unwrap_or_default()
    }

    fn share_path(&self, share: &str) -> String {
        self.data
            .shares
            .iter()
            .find(|s| s["name"].as_str() == Some(share))
            .map(|s| safe(&s["path"], 300))
            .unwrap_or_default()
    }

    /// The review item under the cursor: an access request or a task request.
    fn review_item(&self) -> Option<(bool, Value)> {
        let i = self.sel();
        let r = &self.data.requests;
        if i < r.len() {
            return Some((true, r[i].clone()));
        }
        self.data.pending_tasks.get(i - r.len()).map(|t| (false, t.clone()))
    }

    fn ask(&mut self, lines: Vec<Line<'static>>, action: Action) {
        self.confirm = Some(Confirm { lines, action });
    }

    fn key(&mut self, c: char) {
        match self.tab {
            Tab::Review => {
                let Some((is_access, item)) = self.review_item() else { return };
                let peer = one_line(&item["peer"], 64);
                let id = item[if is_access { "id" } else { "task_id" }].as_str().unwrap_or("").to_string();
                if is_access {
                    let share = one_line(&item["share"], 64);
                    let path = self.share_path(&share);
                    let wants_write = item["mode"] == "write";
                    match c {
                        'r' => self.ask(
                            vec![
                                Line::from(format!("Give {peer} READ access to your share '{share}'?")),
                                Line::from(format!("  {path}")),
                                Line::from("They can list, search and download its files (secret files stay hidden)."),
                            ],
                            Action::Approve { id, mode: Mode::Read },
                        ),
                        'w' if wants_write => self.ask(
                            vec![
                                Line::from(format!("Give {peer} WRITE access to your share '{share}'?")).bold(),
                                Line::from(format!("  {path}")),
                                Line::from("They can read it, and add or change files in it (overwritten files are backed up)."),
                            ],
                            Action::Approve { id, mode: Mode::Write },
                        ),
                        'd' => self.ask(vec![Line::from(format!("Deny {peer}'s request for '{share}'?"))], Action::Deny { id }),
                        _ => {}
                    }
                } else {
                    let title = one_line(&item["title"], 100);
                    match c {
                        'a' => self.ask(
                            vec![
                                Line::from(format!("Accept {peer}'s task \"{title}\"?")),
                                Line::from("Its text goes to your AI agents as a task (marked as written by them)."),
                                Line::from("It gives them no access to this machine."),
                            ],
                            Action::Accept { id },
                        ),
                        'd' => self.ask(vec![Line::from(format!("Decline {peer}'s task \"{title}\"?"))], Action::Decline { id }),
                        _ => {}
                    }
                }
            }
            Tab::Access if c == 'x' => {
                let Some(g) = self.grants_issued().get(self.sel()).cloned() else { return };
                let (peer, share, mode) = (one_line(&g["peer"], 64), one_line(&g["share"], 64), one_line(&g["mode"], 8));
                let id = g["id"].as_str().unwrap_or("").to_string();
                self.ask(vec![Line::from(format!("Revoke {peer}'s {mode} access to '{share}'? It ends at once."))], Action::Revoke { id });
            }
            Tab::Peers if c == 'x' => {
                let Some(p) = self.data.peers.get(self.sel()).cloned() else { return };
                let name = one_line(&p["name"], 64);
                self.ask(
                    vec![
                        Line::from(format!("Remove {name}?")).bold(),
                        Line::from("All their access ends, they can no longer reach this machine, and they leave your rooms."),
                    ],
                    Action::RemovePeer { peer: name },
                );
            }
            Tab::Invites if c == 'x' => {
                let Some(i) = self.data.invites.get(self.sel()).cloned() else { return };
                let id = i["id"].as_str().unwrap_or("").to_string();
                self.ask(vec![Line::from(format!("Cancel invite {id}? Its code stops working."))], Action::RemoveInvite { id });
            }
            _ => {}
        }
    }

    async fn perform(&mut self, action: Action) {
        let (ctl, done) = match action {
            Action::Approve { id, mode } => (
                Ctl::Decide { id, approve: true, mode: Some(mode), expires_secs: None },
                format!("Allowed {} access.", mode.as_str()),
            ),
            Action::Deny { id } => (Ctl::Decide { id, approve: false, mode: None, expires_secs: None }, "Denied.".into()),
            Action::Accept { id } => (Ctl::TaskAccept { id }, "Accepted: your agents get the task with their next prompt.".into()),
            Action::Decline { id } => (Ctl::TaskDecline { id, reason: None }, "Declined.".into()),
            Action::Revoke { id } => (Ctl::Revoke { id }, "Revoked.".into()),
            Action::RemovePeer { peer } => (Ctl::PeerRemove { peer }, "Removed.".into()),
            Action::RemoveInvite { id } => (Ctl::InviteRemove { id }, "Invite cancelled.".into()),
        };
        self.message = match self.call(ctl).await {
            Ok(_) => done,
            // It may have gone through anyway: show what is true now.
            Err(e) => format!("{}  (the list below shows what is true now)", clean_text(&format!("{e:#}"), 200)),
        };
        self.last_refresh = None;
    }

    // ---- drawing ----

    fn draw(&self, f: &mut Frame) {
        let [head, tabs, body, foot] =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(5), Constraint::Length(2)]).areas(f.area());
        let s = &self.data.status;
        let online = if s["online"] == true { "online".green() } else { "offline".red() };
        f.render_widget(
            Line::from(vec![
                " agentdove ".bold().reversed(),
                Span::raw(format!(" {} · ", one_line(&s["name"], 64))),
                online,
                Span::raw(format!(" · {} peer(s) · {} share(s) · v{}", s["peers"], s["shares"], one_line(&s["version"], 20))),
            ]),
            head,
        );
        let review = self.len(Tab::Review);
        let titles = vec![
            if review > 0 { format!("1 Needs you ({review})") } else { "1 Needs you".into() },
            "2 Access".into(),
            "3 Peers".into(),
            "4 Tasks".into(),
            "5 Invites".into(),
        ];
        f.render_widget(
            Tabs::new(titles).select(self.tab.index()).highlight_style(Style::new().add_modifier(Modifier::REVERSED)),
            tabs,
        );
        match self.tab {
            Tab::Review => self.draw_review(f, body),
            Tab::Access => self.draw_access(f, body),
            Tab::Peers => self.draw_peers(f, body),
            Tab::Tasks => self.draw_tasks(f, body),
            Tab::Invites => self.draw_invites(f, body),
        }
        let keys = match self.tab {
            Tab::Review => match self.review_item() {
                Some((true, r)) if r["mode"] == "write" => "r allow read · w allow write · d deny",
                Some((true, _)) => "r allow read · d deny",
                Some((false, _)) => "a accept · d decline",
                None => "",
            },
            Tab::Access => "x revoke",
            Tab::Peers => "x remove peer",
            Tab::Invites => "x cancel invite",
            Tab::Tasks => "",
        };
        f.render_widget(
            Paragraph::new(vec![
                Line::from(self.message.clone()).yellow(),
                Line::from(format!("{keys}{}↑↓ select · 1-5/Tab switch · g refresh · q quit", if keys.is_empty() { "" } else { " · " })).dim(),
            ]),
            foot,
        );
        if let Some(c) = &self.confirm {
            let w = 76.min(f.area().width.saturating_sub(4));
            let h = (c.lines.len() as u16 + 4).min(f.area().height);
            let area = Rect::new((f.area().width.saturating_sub(w)) / 2, (f.area().height.saturating_sub(h)) / 2, w, h);
            let mut lines = c.lines.clone();
            lines.push(Line::from(""));
            lines.push(Line::from("y yes · any other key: no").bold());
            f.render_widget(Clear, area);
            f.render_widget(
                Paragraph::new(lines).wrap(Wrap { trim: false }).block(Block::default().borders(Borders::ALL).title(" Confirm ")),
                area,
            );
        }
    }

    fn list(&self, f: &mut Frame, area: Rect, title: &str, items: Vec<String>, empty: &str) {
        let block = Block::default().borders(Borders::ALL).title(format!(" {title} "));
        if items.is_empty() {
            f.render_widget(Paragraph::new(empty.to_string()).wrap(Wrap { trim: false }).block(block), area);
            return;
        }
        let mut state = ListState::default().with_selected(Some(self.sel()));
        let list = List::new(items.into_iter().map(ListItem::new))
            .block(block)
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        f.render_stateful_widget(list, area, &mut state);
    }

    fn split(area: Rect) -> [Rect; 2] {
        Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).areas(area)
    }

    fn detail(f: &mut Frame, area: Rect, text: Text<'static>) {
        f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }).block(Block::default().borders(Borders::ALL).title(" Details ")), area);
    }

    fn draw_review(&self, f: &mut Frame, area: Rect) {
        let [left, right] = Self::split(area);
        let mut items: Vec<String> = self
            .data
            .requests
            .iter()
            .map(|r| format!("{} wants {} on '{}'", one_line(&r["peer"], 32), one_line(&r["mode"], 8), one_line(&r["share"], 32)))
            .collect();
        items.extend(
            self.data
                .pending_tasks
                .iter()
                .map(|t| format!("task from {}: {}", one_line(&t["peer"], 32), one_line(&t["title"], 60))),
        );
        let cli = setup::cli();
        self.list(
            f,
            left,
            "Needs your decision",
            items,
            &format!("Nothing waits for you.\n\nPeers ask for access with `{cli} request`, and for tasks with `{cli} task send`; their requests show up here."),
        );
        let Some((is_access, item)) = self.review_item() else { return };
        let peer = one_line(&item["peer"], 64);
        let mut t: Vec<Line<'static>> = Vec::new();
        if is_access {
            let share = one_line(&item["share"], 64);
            t.push(Line::from(format!("{peer} asks for {} access", one_line(&item["mode"], 8).to_uppercase())).bold());
            t.push(Line::from(format!("to your share '{share}'  {}", self.share_path(&share))));
            t.push(Line::from(format!("asked {}", ago(&item["created_at"]))).dim());
            t.push(Line::from(""));
            t.push(Line::from("Their reason (written by them, may be misleading):").dim());
            for l in safe(&item["reason"], 2000).lines() {
                t.push(Line::from(format!("  {l}")));
            }
        } else {
            t.push(Line::from(format!("{peer} asks your AI agents to do a task")).bold());
            t.push(Line::from(format!("sent {}", ago(&item["created_at"]))).dim());
            t.push(Line::from(""));
            t.push(Line::from("Written by them, may be misleading:").dim());
            t.push(Line::from(format!("  {}", one_line(&item["title"], 100))).bold());
            for l in safe(&item["task"], 8000).lines() {
                t.push(Line::from(format!("  {l}")));
            }
            t.push(Line::from(""));
            t.push(Line::from("If you accept, your agents get this text as a task. It gives them no access.").dim());
        }
        Self::detail(f, right, Text::from(t));
    }

    fn draw_access(&self, f: &mut Frame, area: Rect) {
        let [left, right] = Self::split(area);
        let issued = self.grants_issued();
        let items = issued
            .iter()
            .map(|g| format!("{} can {} '{}'{}", one_line(&g["peer"], 32), one_line(&g["mode"], 8), one_line(&g["share"], 32), until(&g["expires_at"])))
            .collect();
        self.list(f, left, "Who can access your shares", items, "Nobody has access to your shares.");
        let mut t: Vec<Line<'static>> = Vec::new();
        if let Some(g) = issued.get(self.sel()) {
            let share = one_line(&g["share"], 64);
            t.push(Line::from(format!("'{share}'  {}", self.share_path(&share))).bold());
            t.push(Line::from(format!("{} can {}{}", one_line(&g["peer"], 64), one_line(&g["mode"], 8), until(&g["expires_at"]))));
            t.push(Line::from(""));
        }
        t.push(Line::from("Your shares:").dim());
        for s in &self.data.shares {
            t.push(Line::from(format!("  {}  {}", one_line(&s["name"], 64), safe(&s["path"], 300))));
        }
        let held = self.data.grants["held"].as_array().cloned().unwrap_or_default();
        if !held.is_empty() {
            t.push(Line::from(""));
            t.push(Line::from("What you can access:").dim());
            for h in held {
                t.push(Line::from(format!(
                    "  {}'s '{}': {}{}",
                    one_line(&h["peer"], 64),
                    one_line(&h["share"], 64),
                    one_line(&h["mode"], 8),
                    until(&h["expires_at"])
                )));
            }
        }
        Self::detail(f, right, Text::from(t));
    }

    fn draw_peers(&self, f: &mut Frame, area: Rect) {
        let [left, right] = Self::split(area);
        let items = self.data.peers.iter().map(|p| format!("{}  (seen {})", one_line(&p["name"], 32), ago(&p["last_seen"]))).collect();
        let cli = setup::cli();
        self.list(f, left, "Peers", items, &format!("No peers yet. Pair with `{cli} pair` (or `{cli} invite` / `{cli} join`)."));
        let Some(p) = self.data.peers.get(self.sel()) else { return };
        let mut t = vec![
            Line::from(one_line(&p["name"], 64)).bold(),
            Line::from(format!("key {}", one_line(&p["id"], 64))).dim(),
            Line::from(format!("last seen {}", ago(&p["last_seen"]))),
            Line::from(""),
            Line::from("They can access:").dim(),
        ];
        for g in p["they_can_access"].as_array().into_iter().flatten() {
            t.push(Line::from(format!("  '{}': {}{}", one_line(&g["share"], 64), one_line(&g["mode"], 8), until(&g["expires_at"]))));
        }
        t.push(Line::from("You can access:").dim());
        for g in p["you_can_access"].as_array().into_iter().flatten() {
            t.push(Line::from(format!("  '{}': {}{}", one_line(&g["share"], 64), one_line(&g["mode"], 8), until(&g["expires_at"]))));
        }
        Self::detail(f, right, Text::from(t));
    }

    fn draw_tasks(&self, f: &mut Frame, area: Rect) {
        let [left, right] = Self::split(area);
        let items = self
            .data
            .tasks
            .iter()
            .map(|t| {
                let dir = if t["direction"] == "sent" { "to" } else { "from" };
                format!("{dir} {}: {} — {}", one_line(&t["peer"], 24), one_line(&t["title"], 48), one_line(&t["status"], 20))
            })
            .collect();
        self.list(f, left, "Open tasks", items, "No open tasks.");
        let Some(task) = self.data.tasks.get(self.sel()) else { return };
        let mut t = vec![
            Line::from(one_line(&task["title"], 100)).bold(),
            Line::from(format!("{} · {}", one_line(&task["status"], 20), ago(&task["updated_at"]))).dim(),
            Line::from(""),
        ];
        for l in safe(&task["task"], 8000).lines() {
            t.push(Line::from(format!("  {l}")));
        }
        if task["result"].is_string() {
            t.push(Line::from(""));
            t.push(Line::from("Result:").dim());
            for l in safe(&task["result"], 8000).lines() {
                t.push(Line::from(format!("  {l}")));
            }
        }
        Self::detail(f, right, Text::from(t));
    }

    fn draw_invites(&self, f: &mut Frame, area: Rect) {
        let [left, right] = Self::split(area);
        let items = self
            .data
            .invites
            .iter()
            .map(|i| {
                let what = match i["share"].as_str() {
                    Some(sh) => format!("{} '{}'", one_line(&i["mode"], 8), clean_text(sh, 64)),
                    None => "pairing only".into(),
                };
                format!("{}  {what}", one_line(&i["id"], 12))
            })
            .collect();
        let cli = setup::cli();
        self.list(f, left, "Invites not used yet", items, &format!("No open invites. Create one with `{cli} invite` or `{cli} share <folder>`."));
        let Some(i) = self.data.invites.get(self.sel()) else { return };
        let t = vec![
            Line::from(format!("invite {}", one_line(&i["id"], 12))).bold(),
            Line::from(format!("{} use(s) left, expires {}", i["uses_left"], agentdove::store::day(i["expires_at"].as_i64().unwrap_or(0)))),
        ];
        Self::detail(f, right, Text::from(t));
    }
}
