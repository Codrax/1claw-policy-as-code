// Desired (1claw.yaml) vs live (the org) -> a list of changes, and applying them.
//
// What claw-plan owns:
//   - vaults in the file (vaults not in the file are never touched)
//   - agents in the file, and every policy on them inside those vaults
//   - with `prune: true` also agents not in the file and any other policy
//     in the file's vaults (user policies, policies on unlisted agents)

use crate::api::{Agent, Client, Patched, Policy};
use crate::model::{AgentSpec, Config, Live, PolicySpec, Principal, api_time, norm_perms, same_time};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Create,
    Update,
    Delete,
}

impl Action {
    pub fn sign(self) -> char {
        match self {
            Action::Create => '+',
            Action::Update => '~',
            Action::Delete => '-',
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    Vault(String),
    Agent(String),
}

impl Group {
    pub fn label(&self) -> String {
        match self {
            Group::Vault(v) => format!("vault {v}"),
            Group::Agent(a) => format!("agent {a}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    CreateVault { name: String, description: String },
    CreateAgent { name: String, spec: AgentSpec },
    UpdateAgent { id: String, body: Value },
    DeleteAgent { id: String },
    CreatePolicy { vault: String, spec: PolicySpec },
    UpdatePolicy { vault: String, policy_id: String, body: Value },
    /// the API can't clear an expiry with PUT, so delete + create
    ReplacePolicy { vault: String, policy_id: String, spec: PolicySpec },
    DeletePolicy { vault: String, policy_id: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub action: Action,
    pub group: Group,
    pub title: String,
    pub details: Vec<String>,
    /// in 1Claw but not in the file: someone did it by hand
    pub drift: bool,
    pub op: Op,
}

impl Change {
    /// apply order: build things up first, tighten before loosening, remove last
    fn phase(&self) -> u8 {
        match &self.op {
            Op::CreateVault { .. } => 0,
            Op::CreateAgent { .. } => 1,
            Op::UpdateAgent { .. } => 2,
            Op::CreatePolicy { spec, .. } if spec.is_deny() => 3,
            Op::UpdatePolicy { .. } | Op::ReplacePolicy { .. } => 4,
            Op::CreatePolicy { .. } => 5,
            Op::DeletePolicy { .. } => 6,
            Op::DeleteAgent { .. } => 7,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub changes: Vec<Change>,
    /// things in 1Claw we don't manage and leave alone
    pub unmanaged: Vec<(Group, String)>,
    /// reasons the plan can't be applied
    pub errors: Vec<String>,
}

impl Plan {
    pub fn count(&self, a: Action) -> usize {
        self.changes.iter().filter(|c| c.action == a).count()
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    pub fn summary(&self) -> String {
        if self.changes.is_empty() {
            return "No changes. 1Claw matches the file.".into();
        }
        format!(
            "Plan: {} to add, {} to change, {} to remove.",
            self.count(Action::Create),
            self.count(Action::Update),
            self.count(Action::Delete)
        )
    }

    /// changes grouped for display, vaults first, in file order
    pub fn groups(&self) -> Vec<(Group, Vec<&Change>)> {
        let mut keys: Vec<Group> = self.changes.iter().map(|c| c.group.clone()).collect();
        keys.sort();
        keys.dedup();
        keys.into_iter().map(|g| (g.clone(), self.changes.iter().filter(|c| c.group == g).collect())).collect()
    }
}

fn policy_line(p: &PolicySpec) -> String {
    let who = p.principal().map(|p| p.label()).unwrap_or_default();
    let mut s = format!("{who}  {} {} on {}", p.effect(), p.perms().join(", "), p.path);
    if p.priority != 0 {
        s.push_str(&format!("  (priority {})", p.priority));
    }
    if let Some(e) = &p.expires_at {
        s.push_str(&format!("  until {e}"));
    }
    s
}

fn live_spec(p: &Policy, live: &Live) -> PolicySpec {
    let perms = norm_perms(&p.permissions);
    let (agent, user) = if p.principal_type == "agent" {
        (Some(live.agent_name(&p.principal_id).unwrap_or(&p.principal_id).to_string()), None)
    } else {
        (None, Some(p.principal_id.clone()))
    };
    PolicySpec {
        agent,
        user,
        path: p.secret_path_pattern.clone(),
        allow: (!p.is_deny()).then(|| perms.clone()),
        deny: p.is_deny().then_some(perms),
        priority: p.priority,
        expires_at: p.expires_at.clone().filter(|s| !s.is_empty()),
    }
}

fn list(v: &[String]) -> String {
    if v.is_empty() { "(none)".into() } else { format!("[{}]", v.join(", ")) }
}

pub fn plan(cfg: &Config, live: &Live) -> Plan {
    let mut out = Plan::default();

    // agent names must be unique in the org for name -> id to work
    let mut by_name: HashMap<&str, &Agent> = HashMap::new();
    for a in &live.agents {
        if by_name.insert(a.name.as_str(), a).is_some() && cfg.agents.contains_key(&a.name) {
            out.errors.push(format!("there are two agents called \"{}\" in 1Claw, rename one so they can be told apart", a.name));
        }
    }
    let vault_by_name: HashMap<&str, &str> = live.vaults.iter().map(|v| (v.name.as_str(), v.id.as_str())).collect();

    // --- vaults + their policies ---
    for (vname, vspec) in &cfg.vaults {
        let g = Group::Vault(vname.clone());
        let Some(&vid) = vault_by_name.get(vname.as_str()) else {
            out.changes.push(Change {
                action: Action::Create,
                group: g.clone(),
                title: format!("create vault {vname}"),
                details: if vspec.description.is_empty() { vec![] } else { vec![format!("description: {}", vspec.description)] },
                drift: false,
                op: Op::CreateVault { name: vname.clone(), description: vspec.description.clone() },
            });
            for p in &vspec.policies {
                out.changes.push(create_policy(&g, vname, p));
            }
            continue;
        };

        let mut lives: Vec<(&Policy, PolicySpec)> = live.policies.iter().filter(|p| p.vault_id == vid).map(|p| (p, live_spec(p, live))).collect();
        let mut todo: Vec<&PolicySpec> = vec![];
        // pass 1: same principal, path and effect
        let mut pending: Vec<&PolicySpec> = vec![];
        for want in &vspec.policies {
            let pos = lives.iter().position(|(_, have)| have.principal() == want.principal() && have.path == want.path && have.is_deny() == want.is_deny());
            match pos {
                Some(i) => {
                    let (lp, have) = lives.remove(i);
                    diff_policy(&mut out, &g, vname, lp, &have, want);
                }
                None => pending.push(want),
            }
        }
        // pass 2: allow <-> deny flips on the same path
        for want in pending {
            match lives.iter().position(|(_, have)| have.principal() == want.principal() && have.path == want.path) {
                Some(i) => {
                    let (lp, have) = lives.remove(i);
                    diff_policy(&mut out, &g, vname, lp, &have, want);
                }
                None => todo.push(want),
            }
        }
        for want in todo {
            out.changes.push(create_policy(&g, vname, want));
        }
        // leftovers: drift on agents we manage, otherwise only with prune
        for (lp, have) in lives {
            let ours = matches!(have.principal(), Some(Principal::Agent(ref a)) if cfg.agents.contains_key(a));
            if ours || cfg.prune {
                out.changes.push(Change {
                    action: Action::Delete,
                    group: g.clone(),
                    title: format!("remove policy  {}", policy_line(&have)),
                    details: vec![if ours { "not in the file, added outside it".into() } else { "not in the file (prune: true)".into() }],
                    drift: ours,
                    op: Op::DeletePolicy { vault: vname.clone(), policy_id: lp.id.clone() },
                });
            } else {
                out.unmanaged.push((g.clone(), format!("policy  {}", policy_line(&have))));
            }
        }
    }
    for v in live.vaults.iter().filter(|v| !cfg.vaults.contains_key(&v.name)) {
        let n = live.policies.iter().filter(|p| p.vault_id == v.id).count();
        out.unmanaged.push((Group::Vault(v.name.clone()), format!("vault {} ({n} {}), not in the file", v.name, if n == 1 { "policy" } else { "policies" })));
    }

    // --- agents ---
    let known_vaults: HashSet<&str> = cfg.vaults.keys().map(|s| s.as_str()).chain(live.vaults.iter().map(|v| v.name.as_str())).collect();
    for (name, spec) in &cfg.agents {
        let g = Group::Agent(name.clone());
        for v in spec.vaults.iter().filter(|v| !known_vaults.contains(v.as_str())) {
            out.errors.push(format!("agent {name}: vault \"{v}\" isn't in the file or in 1Claw"));
        }
        match by_name.get(name.as_str()) {
            None => {
                let mut details = vec![format!("vaults: {}", if spec.vaults.is_empty() { "all".into() } else { list(&spec.vaults) })];
                if !spec.scopes.is_empty() {
                    details.push(format!("scopes: {}", list(&spec.scopes)));
                }
                if let Some(e) = &spec.expires_at {
                    details.push(format!("expires: {e}"));
                }
                if !spec.active {
                    details.push("created disabled".into());
                }
                details.push("a new API key is shown once after apply".into());
                out.changes.push(Change {
                    action: Action::Create,
                    group: g,
                    title: format!("create agent {name}"),
                    details,
                    drift: false,
                    op: Op::CreateAgent { name: name.clone(), spec: spec.clone() },
                });
            }
            Some(a) => {
                if let Some(c) = diff_agent(name, spec, a, live) {
                    out.changes.push(c);
                }
            }
        }
    }
    for a in live.agents.iter().filter(|a| !cfg.agents.contains_key(&a.name)) {
        let g = Group::Agent(a.name.clone());
        if cfg.prune {
            out.changes.push(Change {
                action: Action::Delete,
                group: g,
                title: format!("delete agent {}", a.name),
                details: vec!["not in the file (prune: true), its API key stops working".into()],
                drift: false,
                op: Op::DeleteAgent { id: a.id.clone() },
            });
        } else {
            out.unmanaged.push((g, format!("agent {}, not in the file", a.name)));
        }
    }

    out.changes.sort_by_key(|c| c.phase());
    out
}

fn create_policy(g: &Group, vault: &str, p: &PolicySpec) -> Change {
    Change {
        action: Action::Create,
        group: g.clone(),
        title: format!("add policy  {}", policy_line(p)),
        details: vec![],
        drift: false,
        op: Op::CreatePolicy { vault: vault.to_string(), spec: p.clone() },
    }
}

fn diff_policy(out: &mut Plan, g: &Group, vault: &str, lp: &Policy, have: &PolicySpec, want: &PolicySpec) {
    let mut d = vec![];
    if have.is_deny() != want.is_deny() {
        d.push(format!("effect: {} -> {}", have.effect(), want.effect()));
    }
    if have.perms() != want.perms() {
        d.push(format!("permissions: {} -> {}", list(&have.perms()), list(&want.perms())));
    }
    if have.priority != want.priority {
        d.push(format!("priority: {} -> {}", have.priority, want.priority));
    }
    let exp_changed = !same_time(have.expires_at.as_deref(), want.expires_at.as_deref());
    if exp_changed {
        d.push(format!(
            "expires: {} -> {}",
            have.expires_at.as_deref().unwrap_or("never"),
            want.expires_at.as_deref().unwrap_or("never")
        ));
    }
    if d.is_empty() {
        return;
    }
    let op = if exp_changed && want.expires_at.is_none() {
        d.push("replaced (delete + create), the API can't clear an expiry".into());
        Op::ReplacePolicy { vault: vault.to_string(), policy_id: lp.id.clone(), spec: want.clone() }
    } else {
        Op::UpdatePolicy { vault: vault.to_string(), policy_id: lp.id.clone(), body: policy_body(want, None) }
    };
    out.changes.push(Change {
        action: Action::Update,
        group: g.clone(),
        title: format!("change policy  {}", policy_line(want)),
        details: d,
        drift: false,
        op,
    });
}

fn diff_agent(name: &str, spec: &AgentSpec, a: &Agent, live: &Live) -> Option<Change> {
    let mut body = serde_json::Map::new();
    let mut d = vec![];
    if spec.active != a.is_active {
        body.insert("is_active".into(), json!(spec.active));
        d.push(format!("active: {} -> {}", a.is_active, spec.active));
    }
    let mut have_v: Vec<String> = a.vault_ids.iter().map(|id| live.vault_name(id).unwrap_or(id).to_string()).collect();
    let mut want_v = spec.vaults.clone();
    have_v.sort();
    want_v.sort();
    want_v.dedup();
    if have_v != want_v {
        // ids get filled in at apply time (the vault may not exist yet)
        body.insert("vault_ids".into(), json!(want_v));
        let show = |v: &[String]| if v.is_empty() { "all".into() } else { list(v) };
        d.push(format!("vaults: {} -> {}", show(&have_v), show(&want_v)));
    }
    let mut have_s = a.scopes.clone();
    let mut want_s = spec.scopes.clone();
    have_s.sort();
    want_s.sort();
    if have_s != want_s {
        body.insert("scopes".into(), json!(spec.scopes));
        d.push(format!("scopes: {} -> {}", list(&have_s), list(&want_s)));
    }
    if !same_time(a.expires_at.as_deref(), spec.expires_at.as_deref()) {
        body.insert("expires_at".into(), spec.expires_at.as_deref().map(|e| json!(api_time(e))).unwrap_or(Value::Null));
        d.push(format!("expires: {} -> {}", a.expires_at.as_deref().unwrap_or("never"), spec.expires_at.as_deref().unwrap_or("never")));
    }
    if d.is_empty() {
        return None;
    }
    let title = if d.len() == 1 && body.contains_key("is_active") {
        if spec.active { format!("enable agent {name}") } else { format!("disable agent {name}") }
    } else {
        format!("update agent {name}")
    };
    if a.is_active && !spec.active {
        d.push("its tokens stop working until it's enabled again".into());
    }
    Some(Change { action: Action::Update, group: Group::Agent(name.to_string()), title, details: d, drift: false, op: Op::UpdateAgent { id: a.id.clone(), body: Value::Object(body) } })
}

/// body for POST (with principal) or PUT (without) on /policies
pub fn policy_body(p: &PolicySpec, principal_id: Option<&str>) -> Value {
    let mut b = json!({
        "permissions": p.perms(),
        "effect": p.effect(),
        "priority": p.priority,
    });
    if let Some(e) = &p.expires_at {
        b["expires_at"] = json!(api_time(e));
    }
    if let Some(id) = principal_id {
        b["secret_path_pattern"] = json!(p.path);
        b["principal_type"] = json!(if p.agent.is_some() { "agent" } else { "user" });
        b["principal_id"] = json!(id);
    }
    b
}

pub fn agent_body(name: &str, spec: &AgentSpec, vault_ids: Vec<String>) -> Value {
    let mut b = json!({
        "name": name,
        "auth_method": "api_key",
        // the file is the whole truth about this agent's policies
        "skip_default_policy": true,
    });
    if !spec.description.is_empty() {
        b["description"] = json!(spec.description);
    }
    if !spec.scopes.is_empty() {
        b["scopes"] = json!(spec.scopes);
    }
    if !vault_ids.is_empty() {
        b["vault_ids"] = json!(vault_ids);
    }
    if let Some(e) = &spec.expires_at {
        b["expires_at"] = json!(api_time(e));
    }
    b
}

/// everything we compare against: vaults, agents, and each vault's policies
pub fn fetch(c: &mut Client) -> Result<Live, String> {
    let vaults = c.vaults()?;
    let agents = c.agents()?;
    let mut policies = vec![];
    for v in &vaults {
        policies.extend(c.policies(&v.id)?);
    }
    Ok(Live { vaults, agents, policies })
}

// --- apply ---

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Done,
    Queued(String),
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Step {
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub action: Action,
    pub title: String,
    pub outcome: Outcome,
}

#[derive(Clone, Debug, Default)]
pub struct Applied {
    pub steps: Vec<Step>,
    /// (agent name, one-time api key)
    pub keys: Vec<(String, String)>,
}

impl Applied {
    pub fn failed(&self) -> bool {
        self.steps.iter().any(|s| matches!(s.outcome, Outcome::Failed(_)))
    }

    pub fn summary(&self) -> String {
        let done = self.steps.iter().filter(|s| s.outcome == Outcome::Done).count();
        let queued = self.steps.iter().filter(|s| matches!(s.outcome, Outcome::Queued(_))).count();
        let mut s = format!("Applied {done} change{}", if done == 1 { "" } else { "s" });
        if queued > 0 {
            s.push_str(&format!(", {queued} waiting for approval"));
        }
        if self.failed() {
            s.push_str(", stopped at an error");
        }
        s.push('.');
        s
    }
}

pub fn step_line(s: &Step) -> String {
    match &s.outcome {
        Outcome::Done => format!("✔ {}", s.title),
        Outcome::Queued(id) if id.is_empty() => format!("🕑 {}  (queued for approval)", s.title),
        Outcome::Queued(id) => format!("🕑 {}  (queued for approval {id})", s.title),
        Outcome::Failed(e) => format!("✖ {}  ({e})", s.title),
    }
}

/// Runs the plan in order and stops at the first error (later steps tend to
/// depend on earlier ones). `log` sees every step as it finishes.
pub fn apply(c: &mut Client, plan: &Plan, live: &Live, log: &mut dyn FnMut(&Step)) -> Applied {
    let mut vaults: HashMap<String, String> = live.vaults.iter().map(|v| (v.name.clone(), v.id.clone())).collect();
    let mut agents: HashMap<String, String> = live.agents.iter().map(|a| (a.name.clone(), a.id.clone())).collect();
    let mut out = Applied::default();
    for ch in &plan.changes {
        let r = run_one(c, ch, &mut vaults, &mut agents, &mut out.keys);
        let step = Step {
            action: ch.action,
            title: ch.title.clone(),
            outcome: match r {
                Ok(Patched::Done) => Outcome::Done,
                Ok(Patched::Queued(id)) => Outcome::Queued(id),
                Err(e) => Outcome::Failed(e),
            },
        };
        log(&step);
        let stop = matches!(step.outcome, Outcome::Failed(_));
        out.steps.push(step);
        if stop {
            break;
        }
    }
    out
}

fn ids(names: &[String], vaults: &HashMap<String, String>) -> Result<Vec<String>, String> {
    names.iter().map(|n| vaults.get(n).cloned().ok_or_else(|| format!("no vault called {n}"))).collect()
}

fn run_one(
    c: &mut Client,
    ch: &Change,
    vaults: &mut HashMap<String, String>,
    agents: &mut HashMap<String, String>,
    keys: &mut Vec<(String, String)>,
) -> Result<Patched, String> {
    let vid = |vaults: &HashMap<String, String>, v: &str| vaults.get(v).cloned().ok_or_else(|| format!("vault {v} doesn't exist"));
    let principal = |agents: &HashMap<String, String>, p: &PolicySpec| -> Result<String, String> {
        match p.principal() {
            Some(Principal::Agent(a)) => agents.get(&a).cloned().ok_or_else(|| format!("agent {a} doesn't exist")),
            Some(Principal::User(u)) => Ok(u),
            None => Err("policy without agent or user".into()),
        }
    };
    match &ch.op {
        Op::CreateVault { name, description } => {
            let v = c.create_vault(name, description)?;
            vaults.insert(name.clone(), v.id);
        }
        Op::CreateAgent { name, spec } => {
            let (a, key) = c.create_agent(&agent_body(name, spec, ids(&spec.vaults, vaults)?))?;
            agents.insert(name.clone(), a.id.clone());
            if let Some(k) = key.filter(|k| !k.is_empty()) {
                keys.push((name.clone(), k));
            }
            if !spec.active {
                return c.update_agent(&a.id, &json!({ "is_active": false }));
            }
        }
        Op::UpdateAgent { id, body } => {
            let mut body = body.clone();
            if let Some(names) = body.get("vault_ids").and_then(|v| v.as_array()) {
                let names: Vec<String> = names.iter().filter_map(|n| n.as_str().map(str::to_string)).collect();
                body["vault_ids"] = json!(ids(&names, vaults)?);
            }
            return c.update_agent(id, &body);
        }
        Op::DeleteAgent { id } => c.delete_agent(id)?,
        Op::CreatePolicy { vault, spec } => {
            let v = vid(vaults, vault)?;
            c.create_policy(&v, &policy_body(spec, Some(&principal(agents, spec)?)))?;
        }
        Op::UpdatePolicy { vault, policy_id, body } => {
            c.update_policy(&vid(vaults, vault)?, policy_id, body)?;
        }
        Op::ReplacePolicy { vault, policy_id, spec } => {
            let v = vid(vaults, vault)?;
            // create first so there's no gap where access is wrong... except
            // the server may reject a duplicate, so delete first instead
            c.delete_policy(&v, policy_id)?;
            c.create_policy(&v, &policy_body(spec, Some(&principal(agents, spec)?)))?;
        }
        Op::DeletePolicy { vault, policy_id } => c.delete_policy(&vid(vaults, vault)?, policy_id)?,
    }
    Ok(Patched::Done)
}

// --- rendering ---

const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const RED: &str = "\x1b[31m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";

pub fn render(plan: &Plan, color: bool) -> String {
    let c = |code: &'static str| if color { code } else { "" };
    let mut s = String::new();
    for e in &plan.errors {
        s.push_str(&format!("{}error:{} {e}\n", c(RED), c(RESET)));
    }
    for (g, changes) in plan.groups() {
        s.push_str(&format!("\n{}{}{}\n", c(BOLD), g.label(), c(RESET)));
        for ch in changes {
            let col = match ch.action {
                Action::Create => GREEN,
                Action::Update => YELLOW,
                Action::Delete => RED,
            };
            let drift = if ch.drift { format!("  {}(drift){}", c(YELLOW), c(RESET)) } else { String::new() };
            s.push_str(&format!("  {}{} {}{}{drift}\n", c(col), ch.action.sign(), ch.title, c(RESET)));
            for d in &ch.details {
                s.push_str(&format!("      {}{d}{}\n", c(DIM), c(RESET)));
            }
        }
    }
    if !plan.unmanaged.is_empty() {
        s.push_str(&format!("\n{}left alone (not in the file, set prune: true to remove):{}\n", c(DIM), c(RESET)));
        for (_, u) in &plan.unmanaged {
            s.push_str(&format!("  {}? {u}{}\n", c(DIM), c(RESET)));
        }
    }
    s.push_str(&format!("\n{}{}{}\n", c(BOLD), plan.summary(), c(RESET)));
    s
}

/// for $GITHUB_STEP_SUMMARY / PR comments; ```diff colors + and - lines,
/// `!` shows up orange
pub fn markdown(plan: &Plan, file: &str) -> String {
    let mut s = format!("### claw-plan: `{file}`\n\n**{}**\n\n", plan.summary());
    for e in &plan.errors {
        s.push_str(&format!("> ⚠ {e}\n\n"));
    }
    if !plan.changes.is_empty() {
        s.push_str("```diff\n");
        for (g, changes) in plan.groups() {
            s.push_str(&format!("# {}\n", g.label()));
            for ch in changes {
                let sign = match ch.action {
                    Action::Create => '+',
                    Action::Update => '!',
                    Action::Delete => '-',
                };
                s.push_str(&format!("{sign} {}{}\n", ch.title, if ch.drift { "  (drift: added outside the file)" } else { "" }));
                for d in &ch.details {
                    s.push_str(&format!("#     {d}\n"));
                }
            }
        }
        s.push_str("```\n");
    }
    if !plan.unmanaged.is_empty() {
        s.push_str(&format!("\n<details><summary>{} not in the file, left alone</summary>\n\n", plan.unmanaged.len()));
        for (_, u) in &plan.unmanaged {
            s.push_str(&format!("- {u}\n"));
        }
        s.push_str("\n</details>\n");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Vault;

    fn live() -> Live {
        Live {
            vaults: vec![
                Vault { id: "v1".into(), name: "production".into(), description: None },
                Vault { id: "v9".into(), name: "sandbox".into(), description: None },
            ],
            agents: vec![
                Agent { id: "a1".into(), name: "deploy-bot".into(), is_active: true, vault_ids: vec!["v1".into()], ..Default::default() },
                Agent { id: "a2".into(), name: "old-bot".into(), is_active: true, ..Default::default() },
                Agent { id: "a3".into(), name: "intern-bot".into(), is_active: true, ..Default::default() },
            ],
            policies: vec![
                pol("p1", "v1", "a1", "db/**", &["read"], false, 0),
                pol("p2", "v1", "a1", "legacy/**", &["read"], false, 0),
                pol("p3", "v1", "a2", "**", &["read"], false, 0),
                Policy { principal_type: "user".into(), ..pol("p4", "v1", "u-1", "**", &["read", "write"], false, 0) },
                pol("p5", "v9", "a3", "**", &["read"], false, 0),
            ],
        }
    }

    fn pol(id: &str, v: &str, who: &str, path: &str, perms: &[&str], deny: bool, prio: i64) -> Policy {
        Policy {
            id: id.into(),
            vault_id: v.into(),
            secret_path_pattern: path.into(),
            principal_type: "agent".into(),
            principal_id: who.into(),
            permissions: perms.iter().map(|s| s.to_string()).collect(),
            effect: Some(if deny { "deny" } else { "allow" }.into()),
            priority: prio,
            expires_at: None,
        }
    }

    const FILE: &str = r#"
vaults:
  production:
    policies:
      - agent: deploy-bot
        path: db/**
        allow: [read, list]
      - agent: ci-runner
        path: stripe/*
        allow: [read]
      - agent: ci-runner
        path: stripe/live_*
        deny: [read]
  staging:
    policies:
      - agent: ci-runner
        path: "**"
        allow: [read]
agents:
  deploy-bot:
    vaults: [production]
  ci-runner:
    vaults: [production, staging]
  old-bot:
    active: false
"#;

    fn titles(p: &Plan) -> Vec<String> {
        p.changes.iter().map(|c| format!("{} {}", c.action.sign(), c.title)).collect()
    }

    #[test]
    fn full_plan() {
        let cfg = Config::parse(FILE).unwrap();
        let p = plan(&cfg, &live());
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        let t = titles(&p);
        // vault first, then agents, then policies (deny before allow), removals last
        assert_eq!(t[0], "+ create vault staging");
        assert_eq!(t[1], "+ create agent ci-runner");
        assert_eq!(t[2], "~ disable agent old-bot");
        assert!(t[3].starts_with("+ add policy  ci-runner  deny read on stripe/live_*"), "{t:?}");
        assert!(t[4].starts_with("~ change policy  deploy-bot  allow read, list on db/**"), "{t:?}");
        assert_eq!(p.count(Action::Create), 5);
        assert_eq!(p.count(Action::Update), 2);
        // legacy/** on deploy-bot: drift. old-bot's ** policy: old-bot is in the file, so it's ours too
        let dels: Vec<&Change> = p.changes.iter().filter(|c| c.action == Action::Delete).collect();
        assert_eq!(dels.len(), 2, "{t:?}");
        assert!(dels.iter().all(|c| c.drift));
        assert!(dels[0].title.contains("legacy/**"));
        // the user policy, the sandbox vault and intern-bot are not ours
        assert_eq!(p.unmanaged.len(), 3, "{:?}", p.unmanaged);
        assert!(p.summary().contains("5 to add, 2 to change, 2 to remove"));
    }

    #[test]
    fn prune_takes_the_rest() {
        let mut cfg = Config::parse(FILE).unwrap();
        cfg.prune = true;
        let p = plan(&cfg, &live());
        let t = titles(&p);
        assert!(t.last().unwrap().starts_with("- delete agent intern-bot"), "{t:?}");
        assert!(t.iter().any(|x| x.contains("user u-1")));
        // sandbox isn't in the file, so even prune leaves its policies alone
        assert!(!t.iter().any(|x| x.contains("sandbox")));
        assert_eq!(p.unmanaged.len(), 1);
    }

    #[test]
    fn import_then_plan_is_empty() {
        let l = live();
        let cfg = crate::model::import(&l);
        let p = plan(&cfg, &l);
        assert!(p.is_empty(), "{:#?}", p.changes);
        assert!(p.unmanaged.is_empty());
        assert_eq!(p.summary(), "No changes. 1Claw matches the file.");
    }

    #[test]
    fn effect_flip_is_an_update_and_expiry_clear_is_a_replace() {
        let mut l = live();
        l.policies[0].expires_at = Some("2027-01-01T00:00:00Z".into());
        let cfg = Config::parse("vaults:\n  production:\n    policies:\n      - {agent: deploy-bot, path: 'db/**', deny: [read]}\n      - {agent: deploy-bot, path: 'legacy/**', allow: [read], expires_at: '2027-01-01'}\nagents:\n  deploy-bot: {vaults: [production]}\n").unwrap();
        let mut l2 = l.clone();
        l2.policies[1].expires_at = Some("2027-01-01T00:00:00+00:00".into());
        let p = plan(&cfg, &l2);
        let ups: Vec<&Change> = p.changes.iter().filter(|c| c.action == Action::Update).collect();
        assert_eq!(ups.len(), 1, "{:#?}", p.changes);
        assert!(ups[0].details.iter().any(|d| d == "effect: allow -> deny"));
        assert!(matches!(ups[0].op, Op::ReplacePolicy { .. }));
    }

    #[test]
    fn duplicate_live_names_block() {
        let mut l = live();
        l.agents.push(Agent { id: "a9".into(), name: "deploy-bot".into(), ..Default::default() });
        let p = plan(&Config::parse(FILE).unwrap(), &l);
        assert_eq!(p.errors.len(), 1);
    }

    #[test]
    fn bodies() {
        let spec = PolicySpec { agent: Some("x".into()), path: "db/**".into(), deny: Some(vec!["write".into()]), priority: 3, expires_at: Some("2027-02-01".into()), ..Default::default() };
        let b = policy_body(&spec, Some("a1"));
        assert_eq!(b["effect"], "deny");
        assert_eq!(b["principal_type"], "agent");
        assert_eq!(b["principal_id"], "a1");
        assert_eq!(b["expires_at"], "2027-02-01T00:00:00Z");
        assert!(policy_body(&spec, None).get("principal_id").is_none());
        let a = agent_body("ci", &AgentSpec::default(), vec![]);
        assert_eq!(a["skip_default_policy"], true);
        assert!(a.get("vault_ids").is_none());
    }

    #[test]
    fn renders() {
        let p = plan(&Config::parse(FILE).unwrap(), &live());
        let txt = render(&p, false);
        assert!(txt.contains("\nvault staging\n  + create vault staging"));
        assert!(txt.contains("(drift)"));
        assert!(!txt.contains('\x1b'));
        let md = markdown(&p, "1claw.yaml");
        assert!(md.contains("```diff\n# vault production"));
        assert!(md.contains("\n! change policy"));
    }
}
