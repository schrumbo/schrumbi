use std::path::{Path, PathBuf};

use serde_json::Value;

use super::acp::Kind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Ask,
    AcceptEdits,
    Bypass,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Deny,
    Ask,
    Allow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Everything,
    Edits,
    Asks,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    tool: String,
    spec: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Trust {
    pub mode: Mode,
    allow: Vec<Rule>,
    deny: Vec<Rule>,
    ask: Vec<Rule>,
}

fn rule_of(text: &str) -> Option<Rule> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (tool, spec) = match text.split_once('(') {
        Some((tool, rest)) => (tool.trim(), rest.strip_suffix(')').map(str::trim)),
        None => (text, None),
    };
    if tool.is_empty() {
        return None;
    }
    Some(Rule { tool: group(tool).to_string(), spec: spec.filter(|s| !s.is_empty() && *s != "*").map(str::to_string) })
}

fn rules_in(value: &Value, key: &str) -> Vec<Rule> {
    value.get("permissions").and_then(|p| p.get(key)).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).filter_map(rule_of).collect()
}

fn group(name: &str) -> &str {
    let name = name.strip_prefix("mcp__acp__").unwrap_or(name);
    match name {
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => "Edit",
        "Read" | "Glob" | "Grep" | "LS" | "NotebookRead" => "Read",
        "Bash" | "BashOutput" | "KillShell" | "PowerShell" | "shell" | "execute" => "Bash",
        other => other,
    }
}

fn config_dir() -> Option<PathBuf> {
    match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => dirs::home_dir().map(|h| h.join(".claude")),
    }
}

impl Trust {
    pub fn load() -> Self {
        config_dir().map(|d| Self::read(&d)).unwrap_or_default()
    }

    pub fn read(dir: &Path) -> Self {
        let texts: Vec<String> = ["settings.json", "settings.local.json"].iter().filter_map(|f| std::fs::read_to_string(dir.join(f)).ok()).collect();
        Self::parse(&texts)
    }

    pub fn parse(texts: &[String]) -> Self {
        let mut trust = Self::default();
        let mut disabled = false;
        for value in texts.iter().filter_map(|t| serde_json::from_str::<Value>(t).ok()) {
            let permissions = value.get("permissions");
            match permissions.and_then(|p| p.get("defaultMode")).and_then(Value::as_str) {
                Some("bypassPermissions") => trust.mode = Mode::Bypass,
                Some("acceptEdits") => trust.mode = Mode::AcceptEdits,
                Some(_) => trust.mode = Mode::Ask,
                None => {}
            }
            disabled |= permissions.and_then(|p| p.get("disableBypassPermissionsMode")).and_then(Value::as_str) == Some("disable");
            trust.allow.extend(rules_in(&value, "allow"));
            trust.deny.extend(rules_in(&value, "deny"));
            trust.ask.extend(rules_in(&value, "ask"));
        }
        if disabled && trust.mode == Mode::Bypass {
            trust.mode = Mode::Ask;
        }
        trust
    }

    pub fn verdict(&self, root: &Path, name: &str, kind: Kind, input: Option<&Value>, places: &[PathBuf]) -> Option<Verdict> {
        let tool = group(name);
        let tool = if tool.is_empty() { default_tool(kind) } else { tool };
        let call = Call { root, tool, input, paths: paths_of(input, places) };
        if self.deny.iter().any(|r| r.hits(&call, false)) {
            return Some(Verdict::Deny);
        }
        if self.ask.iter().any(|r| r.hits(&call, false)) {
            return Some(Verdict::Ask);
        }
        if self.allow.iter().any(|r| r.hits(&call, true)) {
            return Some(Verdict::Allow);
        }
        match self.mode {
            Mode::Bypass => Some(Verdict::Allow),
            Mode::AcceptEdits if tool == "Edit" => Some(Verdict::Allow),
            _ => None,
        }
    }

    pub fn allows_edit(&self, root: &Path, path: Option<&Path>) -> bool {
        let places: Vec<PathBuf> = path.map(Path::to_path_buf).into_iter().collect();
        self.verdict(root, "Edit", Kind::Edit, None, &places) == Some(Verdict::Allow)
    }

    pub fn shell_allowed(&self) -> bool {
        let whole = |rules: &[Rule]| rules.iter().any(|r| r.tool == "Bash" && r.spec.is_none());
        !whole(&self.deny) && !whole(&self.ask) && (self.mode == Mode::Bypass || whole(&self.allow))
    }

    pub fn level(&self) -> Level {
        if self.mode == Mode::Bypass {
            Level::Everything
        } else if self.allows_edit(Path::new(""), None) {
            Level::Edits
        } else {
            Level::Asks
        }
    }
}

fn default_tool(kind: Kind) -> &'static str {
    match kind {
        Kind::Execute => "Bash",
        Kind::Edit | Kind::Delete | Kind::Move => "Edit",
        Kind::Read | Kind::Search => "Read",
        _ => "",
    }
}

fn paths_of(input: Option<&Value>, places: &[PathBuf]) -> Vec<String> {
    let named = ["file_path", "path", "notebook_path"].iter().filter_map(|k| input.and_then(|i| i.get(*k)).and_then(Value::as_str)).map(str::to_string);
    named.chain(places.iter().map(|p| p.to_string_lossy().to_string())).collect()
}

struct Call<'a> {
    root: &'a Path,
    tool: &'a str,
    input: Option<&'a Value>,
    paths: Vec<String>,
}

impl Rule {
    fn names(&self, tool: &str) -> bool {
        self.tool == tool || tool.strip_prefix(self.tool.as_str()).is_some_and(|rest| self.tool.starts_with("mcp__") && rest.starts_with("__")) || self.tool.strip_suffix("__*").is_some_and(|p| tool.starts_with(p))
    }

    fn hits(&self, call: &Call, strict: bool) -> bool {
        if !self.names(call.tool) {
            return false;
        }
        let Some(spec) = self.spec.as_deref() else { return true };
        match call.tool {
            "Bash" => match call.input.and_then(|i| i.get("command")).and_then(Value::as_str) {
                Some(command) => command_hits(spec, command, strict),
                None => !strict,
            },
            "Edit" | "Read" => {
                if call.paths.is_empty() {
                    return !strict;
                }
                let one = |p: &String| path_hits(spec, call.root, p);
                if strict { call.paths.iter().all(one) } else { call.paths.iter().any(one) }
            }
            _ => !strict,
        }
    }
}

fn command_hits(spec: &str, command: &str, strict: bool) -> bool {
    let subs: Vec<&str> = command.split([';', '|', '&', '\n']).map(str::trim).filter(|s| !s.is_empty()).collect();
    if strict && (subs.is_empty() || command.contains("$(") || command.contains('`') || command.contains("<(")) {
        return false;
    }
    if strict { subs.iter().all(|s| one_command(spec, s)) } else { subs.iter().any(|s| one_command(spec, s)) }
}

fn one_command(spec: &str, sub: &str) -> bool {
    if let Some(prefix) = spec.strip_suffix(":*") {
        return sub == prefix || sub.strip_prefix(prefix).is_some_and(|rest| rest.starts_with(' '));
    }
    glob(spec, sub, false) || spec.strip_suffix(" *").is_some_and(|prefix| sub == prefix)
}

fn clean(path: &str) -> String {
    let path = path.replace('\\', "/");
    let mut out: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    let lead = if path.starts_with('/') { "/" } else { "" };
    format!("{lead}{}", out.join("/"))
}

fn rooted(path: &str) -> bool {
    path.starts_with('/') || matches!(path.as_bytes(), [l, b':', ..] if l.is_ascii_alphabetic())
}

fn path_hits(spec: &str, root: &Path, path: &str) -> bool {
    let base = clean(&root.to_string_lossy());
    let spec = spec.replace('\\', "/");
    let named = !spec.contains('/');
    let pattern = if let Some(abs) = spec.strip_prefix("//") {
        clean(&format!("/{abs}"))
    } else if let Some(rest) = spec.strip_prefix("~/") {
        clean(&format!("{}/{rest}", dirs::home_dir().map(|h| h.to_string_lossy().to_string()).unwrap_or_default()))
    } else if rooted(&spec) && !spec.starts_with('/') {
        clean(&spec)
    } else if named {
        spec
    } else {
        clean(&format!("{base}/{spec}"))
    };
    let full = match path.strip_prefix("~/") {
        Some(rest) => clean(&format!("{}/{rest}", dirs::home_dir().map(|h| h.to_string_lossy().to_string()).unwrap_or_default())),
        None if rooted(path) => clean(path),
        None => clean(&format!("{base}/{path}")),
    };
    if named {
        return full.split('/').any(|segment| glob(&pattern, segment, true));
    }
    let mut at = full.as_str();
    loop {
        if glob(&pattern, at, true) {
            return true;
        }
        match at.rfind('/') {
            Some(i) if i > 0 => at = at.get(..i).unwrap_or_default(),
            _ => return false,
        }
    }
}

fn glob(pattern: &str, text: &str, paths: bool) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut reach = vec![false; t.len() + 1];
    if let Some(first) = reach.first_mut() {
        *first = true;
    }
    let mut i = 0;
    while let Some(&c) = p.get(i) {
        let mut next = vec![false; t.len() + 1];
        if c == '*' {
            let deep = !paths || p.get(i + 1) == Some(&'*');
            while p.get(i) == Some(&'*') {
                i += 1;
            }
            let mut open = false;
            for (j, slot) in next.iter_mut().enumerate() {
                open |= reach.get(j).copied().unwrap_or(false);
                *slot = open;
                if !deep && t.get(j) == Some(&'/') {
                    open = false;
                }
            }
        } else {
            i += 1;
            for (j, ch) in t.iter().enumerate() {
                if reach.get(j).copied().unwrap_or(false)
                    && *ch == c
                    && let Some(slot) = next.get_mut(j + 1)
                {
                    *slot = true;
                }
            }
        }
        reach = next;
    }
    reach.last().copied().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn trust(settings: Value) -> Trust {
        Trust::parse(&[settings.to_string()])
    }

    fn root() -> PathBuf {
        PathBuf::from("/study")
    }

    fn bash(t: &Trust, command: &str) -> Option<Verdict> {
        t.verdict(&root(), "Bash", Kind::Execute, Some(&json!({ "command": command })), &[])
    }

    fn edit(t: &Trust, name: &str, path: &str) -> Option<Verdict> {
        t.verdict(&root(), name, Kind::Edit, Some(&json!({ "file_path": path })), &[])
    }

    #[test]
    fn bypass_allows_everything_except_what_is_denied() {
        let t = trust(json!({ "permissions": { "defaultMode": "bypassPermissions", "deny": ["Bash(rm *)"] } }));
        assert_eq!(bash(&t, "ls"), Some(Verdict::Allow));
        assert_eq!(bash(&t, "rm -rf x"), Some(Verdict::Deny));
        assert_eq!(edit(&t, "Edit", "/study/a.md"), Some(Verdict::Allow));
        assert_eq!(t.verdict(&root(), "", Kind::Delete, None, &[]), Some(Verdict::Allow));
        assert_eq!(t.verdict(&root(), "WebFetch", Kind::Fetch, None, &[]), Some(Verdict::Allow));
        assert_eq!(t.level(), Level::Everything);
        assert!(t.shell_allowed());
    }

    #[test]
    fn bypass_can_be_disabled_by_the_user() {
        let t = trust(json!({ "permissions": { "defaultMode": "bypassPermissions", "disableBypassPermissionsMode": "disable" } }));
        assert_eq!(t.mode, Mode::Ask);
        assert_eq!(bash(&t, "ls"), None);
    }

    #[test]
    fn accept_edits_allows_only_edits() {
        let t = trust(json!({ "permissions": { "defaultMode": "acceptEdits" } }));
        assert_eq!(edit(&t, "Write", "/study/a.md"), Some(Verdict::Allow));
        assert_eq!(bash(&t, "ls"), None);
        assert_eq!(t.verdict(&root(), "Read", Kind::Read, None, &[]), None);
        assert_eq!(t.level(), Level::Edits);
        assert!(!t.shell_allowed());
        assert!(t.allows_edit(&root(), Some(Path::new("/study/a.md"))));
    }

    #[test]
    fn allow_all_commands_with_one_denied() {
        let t = trust(json!({ "permissions": { "allow": ["Bash(*)"], "deny": ["Bash(gh pr merge*)"] } }));
        assert_eq!(bash(&t, "git status"), Some(Verdict::Allow));
        assert_eq!(bash(&t, "gh pr merge 5"), Some(Verdict::Deny));
        assert_eq!(bash(&t, "ls && gh pr merge 5"), Some(Verdict::Deny));
        assert!(t.shell_allowed());
    }

    #[test]
    fn ask_rules_keep_asking_and_deny_beats_allow() {
        let t = trust(json!({ "permissions": { "defaultMode": "bypassPermissions", "allow": ["Bash"], "ask": ["Bash(git push*)"], "deny": ["Bash(git push --force*)"] } }));
        assert_eq!(bash(&t, "git push"), Some(Verdict::Ask));
        assert_eq!(bash(&t, "git push --force"), Some(Verdict::Deny));
        assert_eq!(bash(&t, "git log"), Some(Verdict::Allow));
    }

    #[test]
    fn command_rules_match_whole_words_and_every_part() {
        let t = trust(json!({ "permissions": { "allow": ["Bash(npm run:*)", "Bash(ls *)"] } }));
        assert_eq!(bash(&t, "npm run build"), Some(Verdict::Allow));
        assert_eq!(bash(&t, "npm run"), Some(Verdict::Allow));
        assert_eq!(bash(&t, "npm runner"), None);
        assert_eq!(bash(&t, "ls -la"), Some(Verdict::Allow));
        assert_eq!(bash(&t, "lsof"), None);
        assert_eq!(bash(&t, "ls && rm x"), None);
        assert_eq!(bash(&t, "ls $(rm x)"), None);
        assert!(!t.shell_allowed());
    }

    #[test]
    fn edit_rules_cover_the_edit_tools_and_match_paths() {
        let t = trust(json!({ "permissions": { "allow": ["Edit(docs/**)", "Write(*.md)"], "deny": ["Edit(//etc/**)", "Edit(secret/**)"] } }));
        assert_eq!(edit(&t, "Write", "/study/docs/a/b.txt"), Some(Verdict::Allow));
        assert_eq!(edit(&t, "MultiEdit", "/study/notes/a.md"), Some(Verdict::Allow));
        assert_eq!(edit(&t, "Edit", "/study/notes/a.txt"), None);
        assert_eq!(edit(&t, "Edit", "/etc/hosts"), Some(Verdict::Deny));
        assert_eq!(edit(&t, "Edit", "/study/docs/../secret/k.md"), Some(Verdict::Deny));
        assert_eq!(edit(&t, "NotebookEdit", "docs/n.ipynb"), Some(Verdict::Allow));
        assert!(!t.allows_edit(&root(), None));
    }

    #[test]
    fn blanket_edit_rules_allow_without_a_path() {
        let t = trust(json!({ "permissions": { "allow": ["Edit"] } }));
        assert!(t.allows_edit(&root(), None));
        assert_eq!(t.level(), Level::Edits);
        let denied = trust(json!({ "permissions": { "allow": ["Write"], "deny": ["Edit(secret/**)"] } }));
        assert!(!denied.allows_edit(&root(), None));
        assert!(denied.allows_edit(&root(), Some(Path::new("/study/a.md"))));
        assert!(!denied.allows_edit(&root(), Some(Path::new("/study/secret/a.md"))));
    }

    #[test]
    fn mcp_rules_name_a_server_or_a_tool() {
        let t = trust(json!({ "permissions": { "allow": ["mcp__notes"], "deny": ["mcp__notes__wipe"] } }));
        let call = |name: &str| t.verdict(&root(), name, Kind::Other, None, &[]);
        assert_eq!(call("mcp__notes__read"), Some(Verdict::Allow));
        assert_eq!(call("mcp__notes__wipe"), Some(Verdict::Deny));
        assert_eq!(call("mcp__notesy__read"), None);
    }

    #[test]
    fn later_files_win_the_mode_and_add_rules() {
        let first = json!({ "permissions": { "defaultMode": "bypassPermissions", "deny": ["Bash(rm *)"] } }).to_string();
        let second = json!({ "permissions": { "defaultMode": "default", "allow": ["Read"] } }).to_string();
        let t = Trust::parse(&[first, second]);
        assert_eq!(t.mode, Mode::Ask);
        assert_eq!(bash(&t, "rm x"), Some(Verdict::Deny));
        assert_eq!(t.verdict(&root(), "Read", Kind::Read, None, &[]), Some(Verdict::Allow));
    }

    #[test]
    fn missing_or_broken_files_add_nothing() {
        let dir = std::env::temp_dir().join(format!("schrumbi-rules-{}", std::process::id()));
        if dir.exists() {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(Trust::read(&dir), Trust::default());
        std::fs::write(dir.join("settings.json"), "{ not json").unwrap();
        std::fs::write(dir.join("settings.local.json"), [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(Trust::read(&dir), Trust::default());
        assert_eq!(Trust::default().level(), Level::Asks);
        std::fs::write(dir.join("settings.local.json"), r#"{"permissions":{"defaultMode":"acceptEdits"}}"#).unwrap();
        assert_eq!(Trust::read(&dir).mode, Mode::AcceptEdits);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn globs_do_not_cross_folders_with_one_star() {
        assert!(glob("/a/*.md", "/a/x.md", true));
        assert!(!glob("/a/*.md", "/a/b/x.md", true));
        assert!(glob("/a/**", "/a/b/x.md", true));
        assert!(glob("ü*", "über", false));
        assert!(!glob("", "x", false));
    }
}
