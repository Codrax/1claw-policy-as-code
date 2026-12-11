// Offline checks on 1claw.yaml. Errors stop a plan, warnings don't.

use crate::access::{expired, overlap};
use crate::model::{Config, PERMISSIONS, Principal, parse_time};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warning,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Issue {
    pub level: Level,
    /// "production / policy 2" style
    pub at: String,
    pub msg: String,
    /// 1-based line in the file, when we could find it
    pub line: Option<usize>,
}

impl Issue {
    pub fn text(&self) -> String {
        let lvl = match self.level {
            Level::Error => "error",
            Level::Warning => "warning",
        };
        match self.line {
            Some(l) => format!("{lvl}: line {l}: {}: {}", self.at, self.msg),
            None => format!("{lvl}: {}: {}", self.at, self.msg),
        }
    }
}

pub fn has_errors(issues: &[Issue]) -> bool {
    issues.iter().any(|i| i.level == Level::Error)
}

/// Parse + lint in one go, the way the CLI and the editor use it.
pub fn check(text: &str, now: chrono::DateTime<chrono::Utc>) -> (Option<Config>, Vec<Issue>) {
    match Config::parse(text) {
        Ok(c) => {
            let issues = lint(&c, text, now);
            (Some(c), issues)
        }
        Err(e) => {
            // serde_yaml puts "at line N column M" in the message
            let line = e.split("at line ").nth(1).and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next()).and_then(|n| n.parse().ok());
            (None, vec![Issue { level: Level::Error, at: "yaml".into(), msg: e, line }])
        }
    }
}

pub fn lint(cfg: &Config, text: &str, now: chrono::DateTime<chrono::Utc>) -> Vec<Issue> {
    let mut out = vec![];
    let mut push = |level, at: String, msg: String, line: Option<usize>| out.push(Issue { level, at, msg, line });

    for (vname, v) in &cfg.vaults {
        if vname.trim().is_empty() || vname.chars().count() > 255 {
            push(Level::Error, format!("vault \"{vname}\""), "vault names must be 1-255 characters".into(), None);
        }
        let mut seen = HashSet::new();
        for (i, p) in v.policies.iter().enumerate() {
            let at = format!("{vname} / policy {}", i + 1);
            let line = policy_line(text, vname, i);
            let who = p.principal();
            match (&p.agent, &p.user) {
                (None, None) => push(Level::Error, at.clone(), "needs `agent:` or `user:`".into(), line),
                (Some(_), Some(_)) => push(Level::Error, at.clone(), "has both `agent:` and `user:`, pick one".into(), line),
                (Some(a), None) if !cfg.agents.contains_key(a) => {
                    push(Level::Error, at.clone(), format!("unknown agent \"{a}\", add it under `agents:`"), line)
                }
                _ => {}
            }
            if p.path.trim().is_empty() {
                push(Level::Error, at.clone(), "empty `path`".into(), line);
            }
            match (&p.allow, &p.deny) {
                (None, None) => push(Level::Error, at.clone(), "needs `allow: [...]` or `deny: [...]`".into(), line),
                (Some(_), Some(_)) => push(Level::Error, at.clone(), "has both `allow` and `deny`, split it into two policies".into(), line),
                _ => {
                    let perms = p.perms();
                    if perms.is_empty() {
                        push(Level::Error, at.clone(), "empty permission list".into(), line);
                    }
                    for x in perms.iter().filter(|x| !PERMISSIONS.contains(&x.as_str())) {
                        push(Level::Error, at.clone(), format!("unknown permission \"{x}\" (read, write, delete, list)"), line);
                    }
                }
            }
            if p.priority < 0 {
                push(Level::Error, at.clone(), "priority can't be negative".into(), line);
            }
            if let Some(e) = &p.expires_at {
                if parse_time(e).is_none() {
                    push(Level::Error, at.clone(), format!("`expires_at: {e}` isn't a date (2027-01-31 or RFC 3339)"), line);
                } else if expired(Some(e), now) {
                    push(Level::Warning, at.clone(), format!("expired on {e}, it does nothing, remove it"), line);
                }
            }
            if !p.is_deny() && p.path.trim_start_matches('/').starts_with("**") && p.perms().iter().any(|x| x == "write" || x == "delete") {
                push(
                    Level::Warning,
                    at.clone(),
                    format!("`{}` gives {} on every secret in the vault, narrow the path", p.path, p.perms().join("+")),
                    line,
                );
            }
            if let Some(w) = &who {
                let key = (w.clone(), p.path.clone(), p.is_deny());
                if !seen.insert(key) {
                    push(Level::Error, at.clone(), format!("duplicate {} policy for {} on {}", p.effect(), w.label(), p.path), line);
                }
            }
        }
        // allow and deny for the same principal at the same priority on overlapping paths
        for (i, a) in v.policies.iter().enumerate() {
            for (j, d) in v.policies.iter().enumerate() {
                if a.is_deny() || !d.is_deny() || a.priority != d.priority || a.principal().is_none() || a.principal() != d.principal() {
                    continue;
                }
                let both: Vec<String> = a.perms().into_iter().filter(|x| d.perms().contains(x)).collect();
                if !both.is_empty() && overlap(&a.path, &d.path) {
                    push(
                        Level::Warning,
                        format!("{vname} / policies {} + {}", i + 1, j + 1),
                        format!(
                            "allow `{}` and deny `{}` overlap at priority {} for {} ({}), deny wins; give one a higher priority if that's not what you want",
                            a.path,
                            d.path,
                            a.priority,
                            a.principal().map(|p| p.label()).unwrap_or_default(),
                            both.join(", ")
                        ),
                        policy_line(text, vname, j),
                    );
                }
            }
        }
    }

    for (name, a) in &cfg.agents {
        let at = format!("agent {name}");
        let line = agent_line(text, name);
        for v in a.vaults.iter().filter(|v| !cfg.vaults.contains_key(*v)) {
            push(Level::Warning, at.clone(), format!("vault \"{v}\" isn't in this file, it has to exist in 1Claw already"), line);
        }
        if let Some(e) = &a.expires_at {
            if parse_time(e).is_none() {
                push(Level::Error, at.clone(), format!("`expires_at: {e}` isn't a date"), line);
            } else if expired(Some(e), now) {
                push(Level::Warning, at.clone(), format!("expired on {e}"), line);
            }
        }
        let me = Principal::Agent(name.clone());
        let used = cfg.vaults.values().flat_map(|v| &v.policies).any(|p| p.principal().as_ref() == Some(&me));
        if !used && a.active {
            push(Level::Warning, at.clone(), "no policies, it can't read anything".into(), line);
        }
    }
    out.sort_by(|a, b| a.level.cmp(&b.level).then(a.line.cmp(&b.line)));
    out
}

// --- finding lines, best effort ---

fn indent(l: &str) -> usize {
    l.len() - l.trim_start().len()
}

fn key_line(lines: &[&str], from: usize, key: &str) -> Option<usize> {
    let bare = key.trim_matches('"');
    (from..lines.len()).find(|&i| {
        let t = lines[i].trim_start();
        [format!("{bare}:"), format!("\"{bare}\":"), format!("'{bare}':")].iter().any(|k| t.starts_with(k.as_str()))
    })
}

fn section(lines: &[&str], name: &str) -> Option<usize> {
    lines.iter().position(|l| indent(l) == 0 && l.starts_with(&format!("{name}:")))
}

fn policy_line(text: &str, vault: &str, idx: usize) -> Option<usize> {
    let lines: Vec<&str> = text.lines().collect();
    let v = key_line(&lines, section(&lines, "vaults")?, vault)?;
    let ind = indent(lines[v]);
    let mut n = 0;
    // the first "- " sets the indent of policy items, deeper ones are lists inside a policy
    let mut item = None;
    for (i, l) in lines.iter().enumerate().skip(v + 1) {
        if !l.trim().is_empty() && !l.trim_start().starts_with('#') && indent(l) <= ind {
            break;
        }
        if l.trim_start().starts_with("- ") && *item.get_or_insert(indent(l)) == indent(l) {
            if n == idx {
                return Some(i + 1);
            }
            n += 1;
        }
    }
    None
}

fn agent_line(text: &str, name: &str) -> Option<usize> {
    let lines: Vec<&str> = text.lines().collect();
    key_line(&lines, section(&lines, "agents")?, name).map(|i| i + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> chrono::DateTime<chrono::Utc> {
        "2026-12-11T00:00:00Z".parse().unwrap()
    }

    fn msgs(text: &str) -> Vec<Issue> {
        check(text, now()).1
    }

    #[test]
    fn clean_file_is_clean() {
        let t = "vaults:\n  prod:\n    policies:\n      - agent: ci\n        path: db/**\n        allow: [read]\nagents:\n  ci: {}\n";
        assert_eq!(msgs(t), vec![]);
    }

    #[test]
    fn unknown_agent_with_line() {
        let t = "vaults:\n  prod:\n    policies:\n      - agent: ci\n        path: db/**\n        allow: [read]\n      - agent: ghost\n        path: x\n        allow: [read]\nagents:\n  ci: {}\n";
        let i = msgs(t);
        assert_eq!(i.len(), 1);
        assert_eq!(i[0].level, Level::Error);
        assert!(i[0].msg.contains("ghost"));
        assert_eq!(i[0].line, Some(7));
    }

    #[test]
    fn overlapping_allow_deny() {
        let t = "vaults:\n  prod:\n    policies:\n      - {agent: ci, path: '**', allow: [read]}\n      - {agent: ci, path: 'stripe/*', deny: [read, write]}\n      - {agent: ci, path: 'db/*', deny: [read], priority: 5}\nagents:\n  ci: {}\n";
        let i = msgs(t);
        assert_eq!(i.len(), 1, "{i:?}");
        assert!(i[0].msg.contains("overlap"));
        assert_eq!(i[0].line, Some(5));
    }

    #[test]
    fn wildcard_write_and_expired() {
        let t = "vaults:\n  prod:\n    policies:\n      - {agent: ci, path: '**', allow: [read, write]}\n      - {agent: ci, path: 'old/*', allow: [read], expires_at: '2025-01-01'}\nagents:\n  ci: {expires_at: '2026-06-01T00:00:00Z'}\n";
        let i = msgs(t);
        assert_eq!(i.iter().filter(|x| x.level == Level::Warning).count(), 3, "{i:?}");
        assert!(i.iter().any(|x| x.msg.contains("every secret")));
        assert!(i.iter().any(|x| x.at == "agent ci" && x.msg.contains("expired")));
    }

    #[test]
    fn structural_errors() {
        let t = "vaults:\n  prod:\n    policies:\n      - {path: a, allow: [read]}\n      - {agent: ci, path: b, allow: [read], deny: [write]}\n      - {agent: ci, path: c, allow: [fly]}\n      - {agent: ci, path: d}\n      - {agent: ci, path: c, allow: [read]}\nagents:\n  ci: {}\n";
        let i = msgs(t);
        assert!(has_errors(&i));
        assert_eq!(i.iter().filter(|x| x.level == Level::Error).count(), 5, "{i:?}");
    }

    #[test]
    fn lines_with_block_lists() {
        let t = "vaults:\n  prod:\n    policies:\n    - agent: ci\n      path: '**'\n      allow:\n      - read\n      - write\n    - agent: ghost\n      path: x\n      allow: [read]\nagents:\n  ci: {}\n";
        let i = msgs(t);
        let ghost = i.iter().find(|x| x.msg.contains("ghost")).unwrap();
        assert_eq!(ghost.line, Some(9));
        assert_eq!(i.iter().find(|x| x.msg.contains("every secret")).unwrap().line, Some(4));
    }

    #[test]
    fn yaml_errors_have_lines() {
        let i = msgs("vaults:\n  prod:\n    policies: [\n");
        assert_eq!(i.len(), 1);
        assert!(i[0].line.is_some());
        let i = msgs("agents:\n  ci:\n    activ: true\n");
        assert!(i[0].msg.contains("activ"));
    }
}
