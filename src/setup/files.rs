//! Edits other programs' config files (JSON with comments, TOML, YAML):
//! one entry is set or removed, everything else in the file (comments,
//! order, formatting) stays as it is.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use jsonc_parser::{
    ParseOptions,
    cst::{CstArray, CstInputValue, CstNode, CstObject, CstRootNode},
};
use serde_json::{Value, json};

use super::{SERVER_NAME, cli, write_config};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// JSON, JSONC or JSON5.
    Json,
    /// TOML with a table per server.
    Toml,
    /// TOML with a list of servers that have a `name`.
    TomlList,
    /// YAML with a mapping of servers.
    Yaml,
}

/// Where an agent keeps its MCP servers.
#[derive(Clone, Debug)]
pub struct Servers {
    pub path: PathBuf,
    pub format: Format,
    /// The keys that lead to the table (or list) of servers.
    pub table: Vec<&'static str>,
}

impl Servers {
    /// agentdove's entry, if it is there.
    pub fn get(&self) -> Result<Option<Value>> {
        let text = read(&self.path)?;
        let all = self.parse(&text)?;
        let table = self.table.iter().try_fold(&all, |v, k| v.get(k));
        Ok(match (self.format, table) {
            (Format::TomlList, Some(t)) => {
                t.as_array().and_then(|l| l.iter().find(|s| s["name"] == SERVER_NAME)).cloned()
            }
            (_, Some(t)) => t.get(SERVER_NAME).filter(|e| !e.is_null()).cloned(),
            (_, None) => None,
        })
    }

    /// Whether the file has an object at `keys` that is not itself a server.
    pub fn has_table(&self, keys: &[&str]) -> bool {
        let v = read(&self.path).and_then(|t| self.parse(&t)).unwrap_or_default();
        keys.iter().try_fold(&v, |v, k| v.get(k)).is_some_and(|t| t.is_object() && !t["type"].is_string())
    }

    pub fn set(&self, entry: &Value) -> Result<()> {
        self.edit(Some(entry)).map(|_| ())
    }

    /// Whether the entry was there.
    pub fn remove(&self) -> Result<bool> {
        if !self.path.exists() || self.get()?.is_none() {
            return Ok(false);
        }
        self.edit(None)
    }

    fn edit(&self, entry: Option<&Value>) -> Result<bool> {
        let text = read(&self.path)?;
        let before = self.parse(&text)?;
        let new = match self.format {
            Format::Json => json_entry(&text, &self.table, SERVER_NAME, entry),
            Format::Toml | Format::TomlList => toml_entry(&text, self.table[0], entry, self.format == Format::TomlList),
            Format::Yaml => yaml_entry(&text, self.table[0], SERVER_NAME, entry),
        }
        .map_err(|e| anyhow!("{} {e:#}; add or remove the agentdove entry yourself (`{} setup json` prints one)", self.path.display(), cli()))?;
        // Nothing but agentdove's entry may have changed.
        let after = self.parse(&new)?;
        if self.without_entry(before) != self.without_entry(after) {
            bail!("could not edit {} without changing something else; add or remove the agentdove entry yourself (`{} setup json` prints one)", self.path.display(), cli());
        }
        if new != text {
            write_config(&self.path, new)?;
        }
        Ok(true)
    }

    fn parse(&self, text: &str) -> Result<Value> {
        let v = match self.format {
            Format::Json => parse_json(text),
            Format::Toml | Format::TomlList => parse_toml(text),
            Format::Yaml => serde_yaml_ng::from_str::<Value>(text).map_err(|e| anyhow!("{e}")),
        }
        .map_err(|e| anyhow!("{} cannot be read ({e}); fix it or add agentdove yourself (`{} setup json`)", self.path.display(), cli()))?;
        match v {
            Value::Null => Ok(json!({})),
            v if v.is_object() => Ok(v),
            _ => bail!("{} does not contain an object", self.path.display()),
        }
    }

    /// `v` without agentdove's entry and the tables that only held it.
    fn without_entry(&self, mut v: Value) -> Value {
        fn strip(v: &mut Value, keys: &[&str]) {
            match keys {
                [] => match v {
                    Value::Object(o) => {
                        o.remove(SERVER_NAME);
                    }
                    Value::Array(l) => l.retain(|s| s["name"] != SERVER_NAME),
                    _ => {}
                },
                [k, rest @ ..] => {
                    if let Some(inner) = v.get_mut(*k) {
                        strip(inner, rest);
                        let empty = inner.is_null() || inner.as_object().is_some_and(|o| o.is_empty()) || inner.as_array().is_some_and(|l| l.is_empty());
                        if empty {
                            v.as_object_mut().map(|o| o.shift_remove(*k));
                        }
                    }
                }
            }
        }
        strip(&mut v, &self.table);
        v
    }
}

/// A config file's text (empty if it does not exist), without a BOM.
pub fn read(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(s.trim_start_matches('\u{feff}').to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(anyhow::Error::from(e).context(format!("reading {}", path.display()))),
    }
}

fn options() -> ParseOptions {
    // What the agents' own parsers forgive; a missing comma is a mistake.
    ParseOptions { allow_missing_commas: false, ..Default::default() }
}

pub fn parse_json(text: &str) -> Result<Value> {
    jsonc_parser::parse_to_serde_value::<Option<Value>>(text, &options()).map(Option::unwrap_or_default).map_err(|e| anyhow!("{e}"))
}

fn input(v: &Value) -> CstInputValue {
    match v {
        Value::Null => CstInputValue::Null,
        Value::Bool(b) => CstInputValue::Bool(*b),
        Value::Number(n) => CstInputValue::Number(n.to_string()),
        Value::String(s) => CstInputValue::String(s.clone()),
        Value::Array(l) => CstInputValue::Array(l.iter().map(input).collect()),
        Value::Object(o) => CstInputValue::Object(o.iter().map(|(k, v)| (k.clone(), input(v))).collect()),
    }
}

fn json_root(text: &str) -> Result<(CstRootNode, CstObject)> {
    let root = CstRootNode::parse(text, &options()).map_err(|e| anyhow!("is not valid JSON ({e})"))?;
    match root.value() {
        None => {
            root.set_value(CstInputValue::Object(Vec::new()));
        }
        Some(CstNode::Container(_)) if root.object_value().is_some() => {}
        Some(_) => bail!("does not contain a JSON object"),
    }
    let object = root.object_value().ok_or_else(|| anyhow!("does not contain a JSON object"))?;
    Ok((root, object))
}

fn is_null(n: &Option<CstNode>) -> bool {
    n.as_ref().is_none_or(|n| n.as_null_keyword().is_some())
}

fn done(root: &CstRootNode) -> String {
    let mut s = root.to_string();
    if !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

/// The object at `keys`, created where it is missing.
fn object_at(mut o: CstObject, keys: &[&str]) -> Result<CstObject> {
    for k in keys {
        let prop = match o.get(k) {
            Some(p) => p,
            None => o.append(k, CstInputValue::Object(Vec::new())),
        };
        if is_null(&prop.value()) {
            prop.set_value(CstInputValue::Object(Vec::new()));
        }
        o = prop.object_value().ok_or_else(|| anyhow!("has something other than an object under \"{k}\""))?;
    }
    Ok(o)
}

/// Removes `keys` as far as they are empty objects now.
fn prune(root: &CstObject, keys: &[&str]) {
    for n in (1..=keys.len()).rev() {
        let parent = keys[..n - 1].iter().try_fold(root.clone(), |o, k| o.object_value(k));
        let Some(prop) = parent.and_then(|p| p.get(keys[n - 1])) else { return };
        let empty = prop.object_value().is_some_and(|o| o.properties().is_empty());
        if !empty {
            return;
        }
        prop.remove();
    }
}

fn json_entry(text: &str, table: &[&str], name: &str, entry: Option<&Value>) -> Result<String> {
    let (root, top) = json_root(text)?;
    match entry {
        Some(v) => {
            let servers = object_at(top, table)?;
            match servers.get(name) {
                Some(p) => p.set_value(input(v)),
                None => {
                    servers.append(name, input(v));
                }
            }
        }
        None => {
            let servers = table.iter().try_fold(top.clone(), |o, k| o.object_value(k));
            if let Some(p) = servers.and_then(|s| s.get(name)) {
                p.remove();
            }
            prune(&top, table);
        }
    }
    Ok(done(&root))
}

/// Adds `add` to, and removes `remove` from, the list of strings at `keys`
/// of a JSON file's text; None if that changes nothing.
pub fn json_list(text: &str, keys: &[&str], add: &[String], remove: &[String]) -> Result<Option<String>> {
    let (table, key) = (&keys[..keys.len() - 1], keys[keys.len() - 1]);
    let (root, top) = json_root(text)?;
    let existing = table.iter().try_fold(top.clone(), |o, k| o.object_value(k)).and_then(|o| o.get(key));
    if existing.as_ref().is_none_or(|p| is_null(&p.value())) && add.is_empty() {
        return Ok(None);
    }
    let parent = object_at(top.clone(), table)?;
    let prop = match parent.get(key) {
        Some(p) => p,
        None => parent.append(key, CstInputValue::Array(Vec::new())),
    };
    if is_null(&prop.value()) {
        prop.set_value(CstInputValue::Array(Vec::new()));
    }
    let list = prop.array_value().ok_or_else(|| anyhow!("has something other than a list under \"{}\"", keys.join(".")))?;
    let text_of = |n: &CstNode| n.as_string_lit().and_then(|s| s.decoded_value().ok());
    let mut changed = false;
    for e in list.elements() {
        if text_of(&e).is_some_and(|t| remove.contains(&t) && !add.contains(&t)) {
            e.remove();
            changed = true;
        }
    }
    for a in add {
        if !list.elements().iter().any(|e| text_of(e).as_deref() == Some(a)) {
            list.append(CstInputValue::String(a.clone()));
            changed = true;
        }
    }
    if !changed {
        return Ok(None);
    }
    if list.elements().is_empty() {
        prop.remove();
        prune(&top, table);
    }
    Ok(Some(done(&root)))
}

fn parse_toml(text: &str) -> Result<Value> {
    use toml_edit::{Item, TableLike, Value as Toml};
    fn table(t: &dyn TableLike) -> Value {
        Value::Object(t.iter().map(|(k, v)| (k.to_string(), item(v))).collect())
    }
    fn value(v: &Toml) -> Value {
        match v {
            Toml::String(s) => json!(s.value()),
            Toml::Integer(n) => json!(n.value()),
            Toml::Boolean(b) => json!(b.value()),
            Toml::Array(l) => Value::Array(l.iter().map(value).collect()),
            Toml::InlineTable(t) => table(t),
            Toml::Float(_) | Toml::Datetime(_) => json!(v.to_string().trim()),
        }
    }
    fn item(i: &Item) -> Value {
        match i {
            Item::None => Value::Null,
            Item::Value(v) => value(v),
            Item::Table(t) => table(t),
            Item::ArrayOfTables(l) => Value::Array(l.iter().map(|t| table(t)).collect()),
        }
    }
    let doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| anyhow!("{}", e.message()))?;
    Ok(table(doc.as_table()))
}

/// Edits the hook handlers of a JSON settings file's text: removes those that
/// are `ours`, then adds `add` (an event, and what to append to its list).
/// None if that changes nothing. `flat`: an event lists its handlers, not
/// groups of them. The rest of the file, and other hooks, stay as they are.
pub fn json_hooks(text: &str, flat: bool, ours: &dyn Fn(&Value) -> bool, add: &[(&str, Value)]) -> Result<Option<String>> {
    let (root, top) = json_root(text)?;
    let handler = |entry: &Value| if flat { entry.clone() } else { entry["hooks"][0].clone() };
    let mut add: Vec<&(&str, Value)> = add.iter().collect();
    let mut changed = false;
    for event in top.object_value("hooks").map(|h| h.properties()).unwrap_or_default() {
        let Some(list) = event.array_value() else { continue };
        // The first of ours is renewed where it is, if the event still has one.
        let mut new = add.iter().position(|(e, _)| event.decoded_name().as_deref() == Some(e)).map(|i| handler(&add.remove(i).1));
        let (wanted, mut here) = (new.clone(), false);
        let mut renew = |list: &CstArray| {
            let mut removed = false;
            for h in list.elements() {
                let Some(v) = h.to_serde_value().filter(|v| ours(v)) else { continue };
                match (new.take(), h.as_object()) {
                    (Some(n), Some(o)) => {
                        if n != v {
                            o.replace_with(input(&n));
                            changed = true;
                        }
                    }
                    _ => {
                        h.remove();
                        (removed, here, changed) = (true, true, true);
                    }
                }
            }
            removed && list.elements().is_empty()
        };
        if flat {
            renew(&list);
        } else {
            for group in list.elements() {
                if group.as_object().and_then(|g| g.array_value("hooks")).is_some_and(|handlers| renew(&handlers)) {
                    group.remove();
                }
            }
        }
        if let (Some(n), Some(_)) = (&wanted, &new) {
            list.append(input(&if flat { n.clone() } else { json!({"hooks": [n]}) }));
            changed = true;
        } else if here && list.elements().is_empty() {
            event.remove();
        }
    }
    for (event, entry) in add {
        let hooks = object_at(top.clone(), &["hooks"])?;
        let prop = hooks.get(event).unwrap_or_else(|| hooks.append(event, CstInputValue::Array(Vec::new())));
        if is_null(&prop.value()) {
            prop.set_value(CstInputValue::Array(Vec::new()));
        }
        prop.array_value().ok_or_else(|| anyhow!("has something other than a list under \"hooks\".\"{event}\""))?.append(input(entry));
        changed = true;
    }
    if !changed {
        return Ok(None);
    }
    prune(&top, &["hooks"]);
    Ok(Some(done(&root)))
}

/// Sets a top-level key of a JSON file's text if it is not there.
pub fn json_default(text: &str, key: &str, value: &Value) -> Result<String> {
    let (root, top) = json_root(text)?;
    if top.get(key).is_none() {
        top.append(key, input(value));
    }
    Ok(done(&root))
}

fn toml_value(v: &Value) -> toml_edit::Value {
    match v {
        Value::Bool(b) => (*b).into(),
        Value::Number(n) => n.as_i64().unwrap_or_default().into(),
        Value::Array(l) => toml_edit::Value::Array(l.iter().map(toml_value).collect()),
        Value::Object(o) => toml_edit::Value::InlineTable(o.iter().map(|(k, v)| (k.as_str(), toml_value(v))).collect()),
        other => other.as_str().unwrap_or_default().into(),
    }
}

/// Calls `f` with every [table] under `t`.
fn each_table(t: &mut toml_edit::Table, f: &mut dyn FnMut(&mut toml_edit::Table)) {
    for (_, item) in t.iter_mut() {
        match item {
            toml_edit::Item::Table(t) => {
                f(t);
                each_table(t, f);
            }
            toml_edit::Item::ArrayOfTables(l) => l.iter_mut().for_each(|t| {
                f(t);
                each_table(t, f);
            }),
            _ => {}
        }
    }
}

fn toml_entry(text: &str, table: &str, entry: Option<&Value>, list: bool) -> Result<String> {
    use toml_edit::{ArrayOfTables, DocumentMut, Item, Table};
    let ours = |t: &Table| t.get("name").and_then(|n| n.as_str()) == Some(SERVER_NAME);
    let before = |t: &Table| t.decor().prefix().and_then(|p| p.as_str()).unwrap_or_default().to_string();
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| anyhow!("is not valid TOML ({})", e.message()))?;
    if list && doc.get(table).is_some_and(|i| i.as_array().is_some_and(|a| a.is_empty())) {
        // `mcp_servers = []` is how Mistral Vibe writes an empty list.
        doc.remove(table);
    }
    if doc.get(table).is_none() {
        let mut t = Table::new();
        t.set_implicit(true);
        doc.insert(table, if list { Item::ArrayOfTables(ArrayOfTables::new()) } else { Item::Table(t) });
    }
    // A new table goes last. Comments after the last one would end up in it:
    // they go before it, and when it is removed back before what follows.
    let mut last = 0;
    each_table(doc.as_table_mut(), &mut |t| last = last.max(t.position().unwrap_or(0)));
    let end = doc.trailing().as_str().unwrap_or_default().to_string();
    let mut row = entry.map(|v| {
        let mut t = Table::new();
        for (k, v) in v.as_object().into_iter().flatten() {
            t.insert(k, Item::Value(toml_value(v)));
        }
        t
    });
    let old = if list {
        let rows = doc[table].as_array_of_tables_mut().ok_or_else(|| anyhow!("does not have \"{table}\" as [[{table}]] tables"))?;
        let at = rows.iter().position(|t| ours(t));
        let old = at.and_then(|i| rows.get(i)).map(before);
        if let Some(r) = &mut row {
            r.decor_mut().set_prefix(old.clone().unwrap_or(format!("{end}\n")));
            r.set_position(Some(at.and_then(|i| rows.get(i)?.position()).unwrap_or(last + 1)));
        }
        let place = at.and_then(|i| rows.get(i)?.position());
        match (at, row) {
            (Some(i), Some(r)) => *rows.get_mut(i).expect("found above") = r,
            (Some(i), None) => {
                rows.remove(i);
            }
            (None, Some(r)) => rows.push(r),
            (None, None) => {}
        }
        old.map(|o| (o, place))
    } else {
        let t = doc[table].as_table_mut().ok_or_else(|| anyhow!("does not have \"{table}\" as a [{table}] table"))?;
        let old = t.get(SERVER_NAME).and_then(|i| i.as_table()).map(|t| (before(t), t.position()));
        match &mut row {
            Some(r) => {
                let (prefix, place) = old.clone().unwrap_or((format!("{end}\n"), None));
                r.decor_mut().set_prefix(prefix);
                r.set_position(Some(place.unwrap_or(last + 1)));
                t.insert(SERVER_NAME, Item::Table(r.clone()));
            }
            None => {
                t.remove(SERVER_NAME);
            }
        }
        old
    };
    let gone = doc.get(table).is_some_and(|i| match i {
        Item::ArrayOfTables(l) => l.is_empty(),
        Item::Table(t) => t.is_empty() && t.is_implicit(),
        _ => false,
    });
    if gone {
        doc.remove(table);
    }
    match (entry, old) {
        (Some(_), None) => doc.set_trailing(""),
        (None, Some((old, place))) if !old.trim().is_empty() => {
            let old = old.strip_suffix('\n').unwrap_or(&old).to_string();
            let after = |t: &Table| t.position().filter(|p| Some(*p) > place);
            let mut next = None;
            each_table(doc.as_table_mut(), &mut |t| next = [next, after(t)].into_iter().flatten().min());
            match next {
                None => doc.set_trailing(format!("{old}{end}")),
                Some(_) => each_table(doc.as_table_mut(), &mut |t| {
                    if t.position() == next && !t.is_implicit() {
                        let prefix = format!("{old}{}", before(t));
                        t.decor_mut().set_prefix(prefix);
                    }
                }),
            }
        }
        _ => {}
    }
    Ok(doc.to_string())
}

/// A YAML key at the start of `line` (after `indent` spaces), plain or quoted.
fn yaml_key<'a>(line: &'a str, indent: usize, key: &str) -> Option<&'a str> {
    let l = line.get(indent..).filter(|_| line.as_bytes()[..indent].iter().all(|b| *b == b' '))?;
    [key.to_string(), format!("\"{key}\""), format!("'{key}'")]
        .iter()
        .find_map(|k| l.strip_prefix(k.as_str()))
        .and_then(|rest| rest.trim_start().strip_prefix(':'))
        .filter(|rest| rest.is_empty() || rest.starts_with([' ', '\t', '\r']))
}

fn yaml_entry(text: &str, table: &str, name: &str, entry: Option<&Value>) -> Result<String> {
    let indent_of = |l: &str| l.len() - l.trim_start_matches(' ').len();
    let content = |l: &str| !l.trim().is_empty() && !l.trim_start().starts_with('#');
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let mut at = lines.iter().position(|l| yaml_key(l, 0, table).is_some());
    // `table: {}` or `table:` with nothing under it: start it anew.
    if let Some(i) = at {
        let value = yaml_key(&lines[i], 0, table).unwrap_or_default();
        let value = value.split(" #").next().unwrap_or_default().trim();
        match value {
            "" => {}
            "{}" | "null" | "~" => lines[i] = format!("{table}:"),
            _ => bail!("writes \"{table}\" on one line"),
        }
    }
    let end_of = |lines: &[String], from: usize, indent: usize| {
        let next = lines[from + 1..].iter().position(|l| content(l) && indent_of(l) <= indent).map_or(lines.len(), |n| from + 1 + n);
        // Comments and blank lines before what follows belong to that.
        (from + 1..next).rev().find(|n| content(&lines[*n])).map_or(from + 1, |n| n + 1)
    };
    let child = at.and_then(|i| lines[i + 1..end_of(&lines, i, 0)].iter().find(|l| content(l)).map(|l| indent_of(l)));
    if let (Some(i), Some(c)) = (at, child) {
        if let Some(n) = lines[i + 1..end_of(&lines, i, 0)].iter().position(|l| yaml_key(l, c, name).is_some()) {
            let from = i + 1 + n;
            let to = end_of(&lines, from, c);
            lines.drain(from..to);
        }
    }
    match entry {
        Some(v) => {
            let i = at.unwrap_or_else(|| {
                lines.push(format!("{table}:"));
                lines.len() - 1
            });
            let pad = " ".repeat(child.unwrap_or(2));
            let mut block = vec![format!("{pad}{name}:")];
            // JSON values are YAML too.
            block.extend(v.as_object().into_iter().flatten().map(|(k, v)| format!("{pad}{pad}{k}: {v}")));
            lines.splice(i + 1..i + 1, block);
        }
        None => {
            let empty = at.take_if(|i| !lines[*i + 1..end_of(&lines, *i, 0)].iter().any(|l| content(l)));
            if let Some(i) = empty {
                lines[i] = format!("{table}: {{}}");
            }
        }
    }
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    Ok(lines.iter().flat_map(|l| [l.as_str(), newline]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new, empty folder.
    fn folder() -> PathBuf {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("agentdove-files-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Sets, replaces and removes agentdove's entry; returns the text with it
    /// and the text after removing it.
    fn round_trip(format: Format, table: &[&'static str], before: &str) -> (String, String) {
        let dir = folder();
        let s = Servers { path: dir.join("sub").join("config"), format, table: table.to_vec() };
        if !before.is_empty() {
            std::fs::create_dir(dir.join("sub")).unwrap();
            std::fs::write(&s.path, before).unwrap();
        }
        assert_eq!(s.get().unwrap(), None);
        assert!(!s.remove().unwrap());
        let old = json!({"name": "agentdove", "command": "/old", "args": ["mcp"]});
        let new = json!({"name": "agentdove", "command": "/a b/\"agentdove\"", "args": ["mcp"], "env": {"AGENTDOVE_HOME": "/ä"}, "on": true, "n": 320});
        s.set(&old).unwrap();
        s.set(&new).unwrap();
        assert_eq!(s.get().unwrap().unwrap(), new, "{}", read(&s.path).unwrap());
        let with = read(&s.path).unwrap();
        s.set(&new).unwrap();
        assert_eq!(read(&s.path).unwrap(), with, "setting it again changes nothing");
        assert!(s.remove().unwrap());
        assert_eq!(s.get().unwrap(), None);
        let after = read(&s.path).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        (with, after)
    }

    #[test]
    fn json_keeps_comments_and_other_servers() {
        let before = "{\n  // my settings\n  \"theme\": \"dark\", /* keep */\n  \"mcpServers\": {\n    \"other\": { \"command\": \"x\" }, // mine\n  },\n}\n";
        let (with, after) = round_trip(Format::Json, &["mcpServers"], before);
        for kept in ["// my settings", "/* keep */", "// mine", "\"other\": { \"command\": \"x\" }"] {
            assert!(with.contains(kept) && after.contains(kept), "{with}\n{after}");
        }
        // JSON5, as OpenClaw reads it.
        let (with, after) = round_trip(Format::Json, &["mcp", "servers"], "{ gateway: { port: 1 }, name: 'me', }");
        assert!(with.contains("gateway: { port: 1 }") && after.contains("name: 'me'") && !after.contains("mcp"), "{with}\n{after}");
        for empty in ["", "{}", " \n", "{\"mcpServers\": null}", "{\"mcpServers\": {}}"] {
            let (_, after) = round_trip(Format::Json, &["mcpServers"], empty);
            assert_eq!(parse_json(&after).unwrap(), json!({}), "{empty:?}");
        }
    }

    #[test]
    fn what_it_does_not_understand_stays_untouched() {
        for (format, table, text) in [
            (Format::Json, "mcp", "{\"mcp\": [1]}"),
            (Format::Json, "mcp", "[1]"),
            (Format::Json, "mcp", "{\"a\": 1 \"b\": 2}"),
            (Format::Toml, "mcp_servers", "mcp_servers = 3\n"),
            (Format::Toml, "mcp_servers", "a = = 1\n"),
            (Format::TomlList, "mcp_servers", "mcp_servers = [{name = \"x\"}]\n"),
            (Format::Yaml, "extensions", "extensions: {a: {cmd: x}}\n"),
            (Format::Yaml, "extensions", "extensions: 3\n"),
            (Format::Yaml, "extensions", "a: [1\n"),
        ] {
            let dir = folder();
            let s = Servers { path: dir.join("config"), format, table: vec![table] };
            std::fs::write(&s.path, text).unwrap();
            assert!(s.set(&json!({"command": "x"})).is_err(), "{text}");
            assert_eq!(std::fs::read_to_string(&s.path).unwrap(), text);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn toml_tables_and_lists() {
        let before = "# mine\nmodel = \"m\" # best\n\n[mcp_servers.other]\ncommand = \"x\"\n\n[ui]\na = 1.5\n";
        let (with, after) = round_trip(Format::Toml, &["mcp_servers"], before);
        assert!(with.contains("# mine") && with.contains("# best") && with.contains("[mcp_servers.agentdove]"), "{with}");
        assert_eq!(after, before);
        assert_eq!(round_trip(Format::Toml, &["mcp_servers"], "a = 1\n").1, "a = 1\n");
        // A comment at the end belongs to the table before it.
        let before = "[models]\ndefault = \"m\"\n# temperature = 0.5\n\n# the end\n";
        for (format, head) in [(Format::Toml, "[mcp_servers.agentdove]"), (Format::TomlList, "[[mcp_servers]]")] {
            let (with, after) = round_trip(format, &["mcp_servers"], before);
            assert!(with.find("# the end").unwrap() < with.find(head).unwrap(), "{with}");
            assert_eq!(after, before);
        }
        // ...also with servers of the user's further up.
        for (format, other) in [(Format::Toml, "[mcp_servers.other]"), (Format::TomlList, "[[mcp_servers]]\nname = \"other\"")] {
            let before = format!("{other}\ncommand = \"x\"\n\n[ui]\na = 1\n# b = 2\n");
            let (with, after) = round_trip(format, &["mcp_servers"], &before);
            assert!(with.starts_with(&before), "{with}");
            assert_eq!(after, before);
        }
        // A table the user adds later: the comment stays before it.
        let new = json!({"name": "agentdove", "command": "x"});
        for list in [false, true] {
            let with = toml_entry("[m]\nd = 1\n# e = 2\n", "mcp_servers", Some(&new), list).unwrap();
            assert_eq!(toml_entry(&(with + "\n[ui]\na = 1\n"), "mcp_servers", None, list).unwrap(), "[m]\nd = 1\n# e = 2\n\n[ui]\na = 1\n");
        }

        let before = "a = 1 # one\n\n[[mcp_servers]]\nname = \"other\"\ntransport = \"stdio\"\n";
        let (with, after) = round_trip(Format::TomlList, &["mcp_servers"], before);
        assert_eq!(with.matches("[[mcp_servers]]").count(), 2, "{with}");
        assert_eq!(after, before);
        assert!(!round_trip(Format::TomlList, &["mcp_servers"], "mcp_servers = []\nb = 2\n").1.contains("mcp_servers"));
    }

    #[test]
    fn yaml_blocks() {
        let before = "# Goose\nGOOSE_MODEL: x # fast\nextensions:\n    # built in\n    developer:\n        enabled: true\n        note: |\n          extensions:\n            agentdove: no\n\n    \"memory\":\n        enabled: false\n\n# the end\nslash: [a, b]\n";
        let (with, after) = round_trip(Format::Yaml, &["extensions"], before);
        assert!(with.contains("\n    agentdove:\n        name: "), "{with}");
        assert_eq!(after, before);
        for (empty, left) in [("", "extensions: {}\n"), ("a: 1\n", "a: 1\nextensions: {}\n"), ("extensions: {} # none\nb: 2\n", "extensions: {}\nb: 2\n"), ("extensions:\nb: 2\n", "extensions: {}\nb: 2\n")] {
            assert_eq!(round_trip(Format::Yaml, &["extensions"], empty).1, left);
        }
        assert!(round_trip(Format::Yaml, &["extensions"], "a: 1\r\n").0.ends_with("\r\n"));
    }

    #[test]
    fn hooks_next_to_the_users() {
        let ours = |h: &Value| h["command"].as_str().is_some_and(|c| c.contains("agentdove"));
        let text = "{\n    // mine\n    \"list\": [1, 2],\n    \"hooks\": {\n        \"Stop\": [{ \"hooks\": [{ \"command\": \"x\" }] }], // stop\n        \"Empty\": []\n    }\n}\n";
        let group = |c: &str| json!({"hooks": [{"command": c}]});
        let add = [("Stop", group("agentdove hook")), ("Start", group("agentdove hook"))];
        let with = json_hooks(text, false, &ours, &add).unwrap().unwrap();
        assert!(with.contains("// mine") && with.contains("// stop") && with.contains("[1, 2]") && with.contains("[{ \"command\": \"x\" }]"), "{with}");
        assert_eq!(parse_json(&with).unwrap()["hooks"], json!({"Stop": [group("x"), group("agentdove hook")], "Empty": [], "Start": [group("agentdove hook")]}));
        // Again: replaced, not added twice.
        assert_eq!(json_hooks(&with, false, &ours, &add).unwrap(), None);
        let other = json_hooks(&with, false, &ours, &[("Stop", group("/b/agentdove hook")), ("Start", group("/b/agentdove hook"))]).unwrap().unwrap();
        assert_eq!(other, with.replace("agentdove hook", "/b/agentdove hook"));
        let without = json_hooks(&with, false, &ours, &[]).unwrap().unwrap();
        assert_eq!(parse_json(&without).unwrap(), parse_json(text).unwrap(), "{without}");
        assert_eq!(json_hooks(&without, false, &ours, &[]).unwrap(), None);
        // A group the user put another handler in stays.
        let shared = "{\"hooks\": {\"Stop\": [{\"hooks\": [{\"command\": \"agentdove hook\"}, {\"command\": \"y\"}]}]}}";
        assert_eq!(parse_json(&json_hooks(shared, false, &ours, &[]).unwrap().unwrap()).unwrap()["hooks"]["Stop"], json!([group("y")]));
        // Handlers listed directly.
        let flat = json_hooks("", true, &ours, &[("E", json!({"command": "agentdove hook"}))]).unwrap().unwrap();
        assert_eq!(parse_json(&flat).unwrap(), json!({"hooks": {"E": [{"command": "agentdove hook"}]}}));
        assert_eq!(parse_json(&json_hooks(&flat, true, &ours, &[]).unwrap().unwrap()).unwrap(), json!({}));
    }

    #[test]
    fn lists_of_strings() {
        let l = |s: &[&str]| s.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let keys = ["permissions", "allow"];
        let text = "{\n  \"permissions\": {\n    \"allow\": [\n      \"Bash(ls)\", // ok\n      \"old\"\n    ]\n  }\n}\n";
        let with = json_list(text, &keys, &l(&["a", "b"]), &l(&["old", "b"])).unwrap().unwrap();
        assert_eq!(parse_json(&with).unwrap(), json!({"permissions": {"allow": ["Bash(ls)", "a", "b"]}}));
        assert!(with.contains("// ok"), "{with}");
        assert_eq!(json_list(&with, &keys, &l(&["a", "b"]), &l(&["old"])).unwrap(), None);
        let only = json_list("", &keys, &l(&["a"]), &[]).unwrap().unwrap();
        assert_eq!(json_list(&only, &keys, &[], &l(&["a"])).unwrap().unwrap().trim(), "{}");
        assert_eq!(json_list("{\"x\": 1}", &keys, &[], &l(&["a"])).unwrap(), None);
        assert!(json_list("{\"permissions\": {\"allow\": \"all\"}}", &keys, &l(&["a"]), &[]).is_err());
    }
}
