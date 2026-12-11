// Who can do what, worked out from the file (not from the server).
//
// Same rules as 1Claw (and agent-leash):
//   - a policy applies when its path pattern matches and it lists the permission
//   - highest priority wins, at equal priority deny beats allow
//   - nothing matches = no access

use crate::model::{Config, PERMISSIONS, PolicySpec, Principal, parse_time};

/// `*` = anything inside one path segment, `**` = any number of segments,
/// `?` = one character.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    match_segs(&segs(pattern), &segs(path))
}

fn segs(s: &str) -> Vec<&str> {
    s.trim_matches('/').split('/').collect()
}

fn match_segs(p: &[&str], s: &[&str]) -> bool {
    match p.first() {
        None => s.is_empty(),
        Some(&"**") => (0..=s.len()).any(|i| match_segs(&p[1..], &s[i..])),
        Some(seg) => !s.is_empty() && match_one(seg.as_bytes(), s[0].as_bytes()) && match_segs(&p[1..], &s[1..]),
    }
}

fn match_one(p: &[u8], s: &[u8]) -> bool {
    match p.first() {
        None => s.is_empty(),
        Some(b'*') => (0..=s.len()).any(|i| match_one(&p[1..], &s[i..])),
        Some(b'?') => !s.is_empty() && match_one(&p[1..], &s[1..]),
        Some(c) => s.first() == Some(c) && match_one(&p[1..], &s[1..]),
    }
}

/// Could some path match both patterns? Exact for `**` and literal segments,
/// a bit generous for two wildcard segments (compares the literal prefixes).
pub fn overlap(a: &str, b: &str) -> bool {
    overlap_segs(&segs(a), &segs(b))
}

fn overlap_segs(a: &[&str], b: &[&str]) -> bool {
    match (a.first(), b.first()) {
        (None, None) => true,
        (Some(&"**"), _) => overlap_segs(&a[1..], b) || (!b.is_empty() && overlap_segs(a, &b[1..])),
        (_, Some(&"**")) => overlap_segs(a, &b[1..]) || (!a.is_empty() && overlap_segs(&a[1..], b)),
        (None, _) | (_, None) => false,
        (Some(x), Some(y)) => seg_overlap(x, y) && overlap_segs(&a[1..], &b[1..]),
    }
}

fn seg_overlap(x: &str, y: &str) -> bool {
    let wild = |s: &str| s.contains(['*', '?']);
    match (wild(x), wild(y)) {
        (false, false) => x == y,
        (true, false) => match_one(x.as_bytes(), y.as_bytes()),
        (false, true) => match_one(y.as_bytes(), x.as_bytes()),
        (true, true) => {
            let px = &x[..x.find(['*', '?']).unwrap_or(x.len())];
            let py = &y[..y.find(['*', '?']).unwrap_or(y.len())];
            px.starts_with(py) || py.starts_with(px)
        }
    }
}

pub fn expired(at: Option<&str>, now: chrono::DateTime<chrono::Utc>) -> bool {
    at.and_then(parse_time).is_some_and(|t| t < now)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub allowed: bool,
    pub why: String,
}

pub fn evaluate(policies: &[&PolicySpec], path: &str, perm: &str, now: chrono::DateTime<chrono::Utc>) -> Verdict {
    let hits: Vec<&&PolicySpec> = policies
        .iter()
        .filter(|p| !expired(p.expires_at.as_deref(), now))
        .filter(|p| p.perms().iter().any(|x| x == perm || x == "admin"))
        .filter(|p| glob_match(&p.path, path))
        .collect();
    let Some(top) = hits.iter().map(|p| p.priority).max() else {
        return Verdict { allowed: false, why: "no policy matches".into() };
    };
    let best: Vec<&&&PolicySpec> = hits.iter().filter(|p| p.priority == top).collect();
    match best.iter().find(|p| p.is_deny()) {
        Some(d) => Verdict { allowed: false, why: format!("denied by {} (priority {})", d.path, d.priority) },
        None => Verdict { allowed: true, why: format!("allowed by {} (priority {})", best[0].path, best[0].priority) },
    }
}

/// One row per agent, one column per (vault, path pattern) in the file.
pub struct Matrix {
    pub agents: Vec<String>,
    pub columns: Vec<(String, String)>,
    /// cells[row][col][perm index], None when the agent can't see the vault at all
    pub cells: Vec<Vec<Option<[Verdict; 4]>>>,
    pub inactive: Vec<bool>,
}

pub fn matrix(cfg: &Config, now: chrono::DateTime<chrono::Utc>) -> Matrix {
    let mut columns = vec![];
    for (vname, v) in &cfg.vaults {
        for p in &v.policies {
            let col = (vname.clone(), p.path.clone());
            if !columns.contains(&col) {
                columns.push(col);
            }
        }
    }
    let agents: Vec<String> = cfg.agents.keys().cloned().collect();
    let mut cells = vec![];
    for a in &agents {
        let spec = &cfg.agents[a];
        let me = Principal::Agent(a.clone());
        let row = columns
            .iter()
            .map(|(vname, path)| {
                if !spec.vaults.is_empty() && !spec.vaults.contains(vname) {
                    return None;
                }
                let ps: Vec<&PolicySpec> = cfg.vaults[vname].policies.iter().filter(|p| p.principal().as_ref() == Some(&me)).collect();
                Some(PERMISSIONS.map(|perm| evaluate(&ps, path, perm, now)))
            })
            .collect();
        cells.push(row);
    }
    let inactive = agents.iter().map(|a| !cfg.agents[a].active || expired(cfg.agents[a].expires_at.as_deref(), now)).collect();
    Matrix { agents, columns, cells, inactive }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> chrono::DateTime<chrono::Utc> {
        "2026-12-11T00:00:00Z".parse().unwrap()
    }

    fn pol(path: &str, allow: &[&str], deny: bool, prio: i64) -> PolicySpec {
        let perms: Vec<String> = allow.iter().map(|s| s.to_string()).collect();
        PolicySpec {
            agent: Some("a".into()),
            path: path.into(),
            allow: (!deny).then(|| perms.clone()),
            deny: deny.then_some(perms),
            priority: prio,
            ..Default::default()
        }
    }

    #[test]
    fn globs() {
        assert!(glob_match("**", "a/b/c"));
        assert!(glob_match("db/**", "db/prod/url"));
        assert!(glob_match("db/**", "db"));
        assert!(glob_match("stripe/*", "stripe/secret_key"));
        assert!(!glob_match("stripe/*", "stripe/live/key"));
        assert!(glob_match("openai/key?", "openai/key2"));
    }

    #[test]
    fn overlaps() {
        assert!(overlap("**", "stripe/key"));
        assert!(overlap("db/**", "db/prod/*"));
        assert!(overlap("stripe/*", "*/key"));
        assert!(overlap("api-*", "api-prod*"));
        assert!(!overlap("db/**", "stripe/**"));
        assert!(!overlap("stripe/*", "stripe/live/key"));
        assert!(!overlap("a-*", "b-*"));
    }

    #[test]
    fn deny_wins_at_same_priority_and_priority_beats_deny() {
        let a = pol("**", &["read"], false, 0);
        let d = pol("stripe/**", &["read"], true, 0);
        assert!(evaluate(&[&a, &d], "openai/key", "read", now()).allowed);
        assert!(!evaluate(&[&a, &d], "stripe/key", "read", now()).allowed);
        let hi = pol("stripe/webhook", &["read"], false, 10);
        assert!(evaluate(&[&a, &d, &hi], "stripe/webhook", "read", now()).allowed);
    }

    #[test]
    fn expired_policies_dont_count() {
        let mut a = pol("**", &["read"], false, 0);
        a.expires_at = Some("2026-01-01T00:00:00Z".into());
        assert!(!evaluate(&[&a], "x", "read", now()).allowed);
    }

    #[test]
    fn matrix_respects_vault_limits() {
        let cfg = Config::parse(
            "vaults:\n  prod:\n    policies:\n      - {agent: ci, path: 'db/**', allow: [read]}\n      - {agent: ops, path: 'db/**', allow: [read, write]}\n  dev:\n    policies:\n      - {agent: ci, path: '**', allow: [read, write]}\nagents:\n  ci: {vaults: [dev]}\n  ops: {}\n",
        )
        .unwrap();
        let m = matrix(&cfg, now());
        assert_eq!(m.agents, vec!["ci", "ops"]);
        let prod = m.columns.iter().position(|c| c.0 == "prod").unwrap();
        let dev = m.columns.iter().position(|c| c.0 == "dev").unwrap();
        assert!(m.cells[0][prod].is_none(), "ci is limited to dev");
        assert!(m.cells[0][dev].as_ref().unwrap()[1].allowed);
        let ops = m.cells[1][prod].as_ref().unwrap();
        assert!(ops[0].allowed && ops[1].allowed && !ops[2].allowed);
    }
}
