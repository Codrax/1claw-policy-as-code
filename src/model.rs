// The 1claw.yaml file: vaults, agents and who can touch which paths.
// Agents are referenced by name everywhere, ids only exist in 1Claw.

use crate::api::{Agent, Policy, Vault};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

pub const FILE_NAME: &str = "1claw.yaml";
pub const PERMISSIONS: [&str; 4] = ["read", "write", "delete", "list"];

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// remove agents and policies that aren't in this file
    #[serde(default, skip_serializing_if = "is_false")]
    pub prune: bool,
    #[serde(default)]
    pub vaults: BTreeMap<String, VaultSpec>,
    #[serde(default)]
    pub agents: BTreeMap<String, AgentSpec>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct VaultSpec {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default)]
    pub policies: Vec<PolicySpec>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AgentSpec {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub active: bool,
    /// vault names the agent is limited to; empty = every vault in the org
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vaults: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

impl Default for AgentSpec {
    fn default() -> Self {
        Self { description: String::new(), active: true, vaults: vec![], scopes: vec![], expires_at: None }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PolicySpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// user id, for policies on people instead of agents
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub priority: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

fn yes() -> bool {
    true
}
fn is_true(b: &bool) -> bool {
    *b
}
fn is_false(b: &bool) -> bool {
    !*b
}
fn is_zero(n: &i64) -> bool {
    *n == 0
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Principal {
    Agent(String),
    User(String),
}

impl Principal {
    pub fn label(&self) -> String {
        match self {
            Principal::Agent(n) => n.clone(),
            Principal::User(u) => format!("user {u}"),
        }
    }
}

impl PolicySpec {
    pub fn principal(&self) -> Option<Principal> {
        match (&self.agent, &self.user) {
            (Some(a), None) => Some(Principal::Agent(a.clone())),
            (None, Some(u)) => Some(Principal::User(u.clone())),
            _ => None,
        }
    }

    pub fn is_deny(&self) -> bool {
        self.deny.is_some() && self.allow.is_none()
    }

    pub fn effect(&self) -> &'static str {
        if self.is_deny() { "deny" } else { "allow" }
    }

    /// sorted + deduped, so [write, read] and [read, write] compare equal
    pub fn perms(&self) -> Vec<String> {
        norm_perms(self.allow.as_ref().or(self.deny.as_ref()).map(|v| v.as_slice()).unwrap_or(&[]))
    }
}

pub fn norm_perms(p: &[String]) -> Vec<String> {
    let mut v: Vec<String> = p.iter().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
    v.sort_by_key(|p| PERMISSIONS.iter().position(|x| x == p).unwrap_or(99));
    v.dedup();
    v
}

/// compare timestamps by instant, not by spelling ("Z" vs "+00:00")
pub fn parse_time(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let s = s.trim();
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(t.with_timezone(&chrono::Utc));
    }
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(0, 0, 0)).map(|d| d.and_utc())
}

pub fn same_time(a: Option<&str>, b: Option<&str>) -> bool {
    match (a.filter(|s| !s.is_empty()), b.filter(|s| !s.is_empty())) {
        (None, None) => true,
        (Some(x), Some(y)) => match (parse_time(x), parse_time(y)) {
            (Some(x), Some(y)) => x == y,
            _ => x == y,
        },
        _ => false,
    }
}

/// what the API wants: full RFC 3339
pub fn api_time(s: &str) -> String {
    parse_time(s).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)).unwrap_or_else(|| s.to_string())
}

impl Config {
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        serde_yaml::from_str(text).map_err(|e| e.to_string())
    }

    pub fn to_yaml(&self) -> String {
        tidy(&serde_yaml::to_string(self).unwrap_or_default())
    }

    pub fn policy_count(&self) -> usize {
        self.vaults.values().map(|v| v.policies.len()).sum()
    }
}

/// What's in the org right now.
#[derive(Debug, Clone, Default)]
pub struct Live {
    pub vaults: Vec<Vault>,
    pub agents: Vec<Agent>,
    pub policies: Vec<Policy>,
}

impl Live {
    pub fn vault_name(&self, id: &str) -> Option<&str> {
        self.vaults.iter().find(|v| v.id == id).map(|v| v.name.as_str())
    }

    pub fn agent_name(&self, id: &str) -> Option<&str> {
        self.agents.iter().find(|a| a.id == id).map(|a| a.name.as_str())
    }
}

/// Write a config that matches the live org exactly (`claw-plan import`).
pub fn import(live: &Live) -> Config {
    let mut cfg = Config::default();
    let names: HashMap<&str, &str> = live.agents.iter().map(|a| (a.id.as_str(), a.name.as_str())).collect();
    for v in &live.vaults {
        let mut ps: Vec<&Policy> = live.policies.iter().filter(|p| p.vault_id == v.id).collect();
        let who = |p: &Policy| names.get(p.principal_id.as_str()).copied().unwrap_or(p.principal_id.as_str()).to_string();
        ps.sort_by(|a, b| (who(a), &a.secret_path_pattern, a.priority).cmp(&(who(b), &b.secret_path_pattern, b.priority)));
        let policies = ps
            .into_iter()
            .map(|p| {
                let (agent, user) = if p.principal_type == "agent" {
                    (Some(names.get(p.principal_id.as_str()).map(|s| s.to_string()).unwrap_or_else(|| p.principal_id.clone())), None)
                } else {
                    (None, Some(p.principal_id.clone()))
                };
                let perms = norm_perms(&p.permissions);
                PolicySpec {
                    agent,
                    user,
                    path: p.secret_path_pattern.clone(),
                    allow: (!p.is_deny()).then(|| perms.clone()),
                    deny: p.is_deny().then_some(perms),
                    priority: p.priority,
                    expires_at: p.expires_at.clone().filter(|s| !s.is_empty()),
                }
            })
            .collect();
        cfg.vaults.insert(v.name.clone(), VaultSpec { description: v.description.clone().unwrap_or_default(), policies });
    }
    for a in &live.agents {
        let mut vaults: Vec<String> = a.vault_ids.iter().map(|id| live.vault_name(id).map(str::to_string).unwrap_or_else(|| id.clone())).collect();
        vaults.sort();
        cfg.agents.insert(
            a.name.clone(),
            AgentSpec {
                description: a.description.clone().unwrap_or_default(),
                active: a.is_active,
                vaults,
                scopes: a.scopes.clone(),
                expires_at: a.expires_at.clone().filter(|s| !s.is_empty()),
            },
        );
    }
    cfg
}

/// serde_yaml writes every list one item per line; short lists of plain
/// words read better as `allow: [read, list]`. Also a blank line between
/// top-level entries.
fn tidy(y: &str) -> String {
    let ind = |l: &str| l.len() - l.trim_start().len();
    let plain = |s: &str| !s.contains(": ") && !s.ends_with(':') && !s.starts_with(['{', '[', '\'', '"', '|', '>', '-']);
    let lines: Vec<&str> = y.lines().collect();
    let mut out: Vec<String> = vec![];
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        if ind(l) == 2 && i > 0 && ind(lines[i - 1]) > 2 {
            out.push(String::new());
        } else if ind(l) == 0 && !out.is_empty() {
            out.push(String::new());
        }
        if l.ends_with(':') {
            // children of "key:" sit at the same indent, of "- key:" two deeper
            let base = if l.trim_start().starts_with("- ") { ind(l) + 2 } else { ind(l) };
            let items: Vec<&str> = lines[i + 1..]
                .iter()
                .take_while(|t| ind(t) == base && t.trim_start().starts_with("- ") && plain(&t.trim_start()[2..]))
                .map(|t| &t.trim_start()[2..])
                .collect();
            if !items.is_empty() && items.iter().map(|s| s.len() + 2).sum::<usize>() < 70 {
                out.push(format!("{l} [{}]", items.join(", ")));
                i += 1 + items.len();
                continue;
            }
        }
        out.push(l.to_string());
        i += 1;
    }
    out.join("\n") + "\n"
}

pub const HEADER: &str = "# 1Claw access as code, see https://github.com/Codrax/1claw-policy-as-code
#   claw-plan plan    what would change
#   claw-plan apply   make it so
";

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
vaults:
  production:
    description: live keys
    policies:
      - agent: deploy-bot
        path: db/**
        allow: [read, list]
      - agent: deploy-bot
        path: stripe/**
        deny: [read]
        priority: 10
agents:
  deploy-bot:
    vaults: [production]
  old-bot:
    active: false
"#;

    #[test]
    fn parses_sample() {
        let c = Config::parse(SAMPLE).unwrap();
        assert!(!c.prune);
        let p = &c.vaults["production"].policies;
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].principal(), Some(Principal::Agent("deploy-bot".into())));
        assert_eq!(p[0].effect(), "allow");
        assert!(p[1].is_deny());
        assert_eq!(p[1].priority, 10);
        assert!(c.agents["deploy-bot"].active);
        assert!(!c.agents["old-bot"].active);
    }

    #[test]
    fn typos_are_errors() {
        let e = Config::parse("vaults:\n  x:\n    polices: []\n").unwrap_err();
        assert!(e.contains("polices"), "{e}");
    }

    #[test]
    fn perms_are_normalised() {
        assert_eq!(norm_perms(&["List".into(), "read".into(), "read".into()]), vec!["read", "list"]);
    }

    #[test]
    fn times_compare_by_instant() {
        assert!(same_time(Some("2027-01-01T00:00:00Z"), Some("2027-01-01T00:00:00+00:00")));
        assert!(same_time(Some("2027-01-01"), Some("2027-01-01T00:00:00Z")));
        assert!(!same_time(Some("2027-01-01"), None));
        assert!(same_time(Some(""), None));
        assert_eq!(api_time("2027-01-01"), "2027-01-01T00:00:00Z");
    }

    #[test]
    fn import_round_trips() {
        let live = Live {
            vaults: vec![Vault { id: "v1".into(), name: "production".into(), description: None }],
            agents: vec![Agent { id: "a1".into(), name: "ci".into(), is_active: true, vault_ids: vec!["v1".into()], ..Default::default() }],
            policies: vec![
                Policy { id: "p1".into(), vault_id: "v1".into(), secret_path_pattern: "db/**".into(), principal_type: "agent".into(), principal_id: "a1".into(), permissions: vec!["list".into(), "read".into()], ..Default::default() },
                Policy { id: "p2".into(), vault_id: "v1".into(), secret_path_pattern: "**".into(), principal_type: "user".into(), principal_id: "u-9".into(), permissions: vec!["write".into()], effect: Some("deny".into()), priority: 5, ..Default::default() },
            ],
        };
        let cfg = import(&live);
        let text = cfg.to_yaml();
        let back = Config::parse(&text).unwrap();
        assert_eq!(back, cfg);
        let ps = &back.vaults["production"].policies;
        assert_eq!(ps[0].agent.as_deref(), Some("ci"));
        assert_eq!(ps[0].allow.as_ref().unwrap(), &vec!["read".to_string(), "list".to_string()]);
        assert_eq!(ps[1].user.as_deref(), Some("u-9"));
        assert!(ps[1].is_deny());
        assert_eq!(back.agents["ci"].vaults, vec!["production"]);
        assert!(!text.contains("active"), "defaults stay out of the file");
    }
}
