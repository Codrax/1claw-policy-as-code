// Blocking client for the parts of the 1Claw API claw-plan touches:
// vaults, their access policies and agents.

use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub const DEFAULT_BASE_URL: &str = "https://api.1claw.co";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyKind {
    User,
    Agent,
}

#[derive(Clone, Debug)]
pub struct Credentials {
    pub base_url: String,
    pub kind: KeyKind,
    pub api_key: String,
}

impl Credentials {
    pub fn new(base_url: &str, key: &str) -> Self {
        let key = key.trim().to_string();
        Self {
            base_url: base_url.trim().to_string(),
            kind: if key.starts_with("ocv_") { KeyKind::Agent } else { KeyKind::User },
            api_key: key,
        }
    }
}

#[derive(Deserialize, Debug, Clone)]
struct TokenResponse {
    access_token: String,
    expires_in: Option<u64>,
}

#[derive(Deserialize, Debug, Clone, Default, PartialEq)]
pub struct Vault {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Deserialize, Debug, Clone, Default, PartialEq)]
pub struct Policy {
    pub id: String,
    #[serde(default)]
    pub vault_id: String,
    pub secret_path_pattern: String,
    #[serde(default)]
    pub principal_type: String,
    #[serde(default)]
    pub principal_id: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub effect: Option<String>,
    #[serde(default)]
    pub priority: i64,
    #[serde(default)]
    pub expires_at: Option<String>,
}

impl Policy {
    pub fn is_deny(&self) -> bool {
        self.effect.as_deref() == Some("deny")
    }
}

#[derive(Deserialize, Debug, Clone, Default, PartialEq)]
pub struct Agent {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default = "yes")]
    pub is_active: bool,
    #[serde(default)]
    pub vault_ids: Vec<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

fn yes() -> bool {
    true
}

/// PATCH /v1/agents/{id} either applies right away or gets parked for approval
#[derive(Debug, Clone, PartialEq)]
pub enum Patched {
    Done,
    Queued(String),
}

pub struct Client {
    http: reqwest::blocking::Client,
    creds: Credentials,
    token: Option<(String, Instant)>,
}

impl Client {
    pub fn new(creds: Credentials) -> Self {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("claw-plan/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("http client");
        Self { http, creds, token: None }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.creds.base_url.trim_end_matches('/'), path)
    }

    pub fn login(&mut self) -> Result<(), String> {
        let endpoint = match self.creds.kind {
            KeyKind::User => "/v1/auth/api-key-token",
            KeyKind::Agent => "/v1/auth/agent-token",
        };
        let resp = self
            .http
            .post(self.url(endpoint))
            .json(&json!({ "api_key": self.creds.api_key }))
            .send()
            .map_err(|e| format!("network error: {e}"))?;
        let tok: TokenResponse = read_json(resp)?;
        // refresh a bit early so we don't race the expiry
        let ttl = tok.expires_in.unwrap_or(900).saturating_sub(30).max(30);
        self.token = Some((tok.access_token, Instant::now() + Duration::from_secs(ttl)));
        Ok(())
    }

    fn bearer(&mut self) -> Result<String, String> {
        match &self.token {
            Some((t, exp)) if Instant::now() < *exp => Ok(t.clone()),
            _ => {
                self.login()?;
                Ok(self.token.as_ref().unwrap().0.clone())
            }
        }
    }

    fn send(&mut self, method: reqwest::Method, path: &str, body: Option<&Value>) -> Result<reqwest::blocking::Response, String> {
        // one retry on 401 in case the token got revoked / expired early
        for attempt in 0..2 {
            let token = self.bearer()?;
            let mut req = self.http.request(method.clone(), self.url(path)).bearer_auth(token);
            if let Some(b) = body {
                req = req.json(b);
            }
            let resp = req.send().map_err(|e| format!("network error: {e}"))?;
            if resp.status() == reqwest::StatusCode::UNAUTHORIZED && attempt == 0 {
                self.token = None;
                continue;
            }
            return Ok(resp);
        }
        unreachable!()
    }

    fn get<T: for<'de> Deserialize<'de>>(&mut self, path: &str) -> Result<T, String> {
        let r = self.send(reqwest::Method::GET, path, None)?;
        read_json(r)
    }

    fn delete(&mut self, path: &str) -> Result<(), String> {
        let r = self.send(reqwest::Method::DELETE, path, None)?;
        // already gone is what we wanted anyway
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(());
        }
        check(r).map(|_| ())
    }

    // --- vaults ---

    pub fn vaults(&mut self) -> Result<Vec<Vault>, String> {
        #[derive(Deserialize)]
        struct R {
            #[serde(default)]
            vaults: Vec<Vault>,
        }
        Ok(self.get::<R>("/v1/vaults")?.vaults)
    }

    pub fn create_vault(&mut self, name: &str, description: &str) -> Result<Vault, String> {
        let mut body = json!({ "name": name });
        if !description.is_empty() {
            body["description"] = json!(description);
        }
        let r = self.send(reqwest::Method::POST, "/v1/vaults", Some(&body))?;
        read_json(r)
    }

    // --- policies ---

    pub fn policies(&mut self, vault_id: &str) -> Result<Vec<Policy>, String> {
        #[derive(Deserialize)]
        struct R {
            #[serde(default)]
            policies: Vec<Policy>,
        }
        let mut ps = self.get::<R>(&format!("/v1/vaults/{}/policies", enc(vault_id)))?.policies;
        for p in &mut ps {
            if p.vault_id.is_empty() {
                p.vault_id = vault_id.to_string();
            }
        }
        Ok(ps)
    }

    pub fn create_policy(&mut self, vault_id: &str, body: &Value) -> Result<Policy, String> {
        let r = self.send(reqwest::Method::POST, &format!("/v1/vaults/{}/policies", enc(vault_id)), Some(body))?;
        read_json(r)
    }

    pub fn update_policy(&mut self, vault_id: &str, policy_id: &str, body: &Value) -> Result<Policy, String> {
        let r = self.send(reqwest::Method::PUT, &format!("/v1/vaults/{}/policies/{}", enc(vault_id), enc(policy_id)), Some(body))?;
        read_json(r)
    }

    pub fn delete_policy(&mut self, vault_id: &str, policy_id: &str) -> Result<(), String> {
        self.delete(&format!("/v1/vaults/{}/policies/{}", enc(vault_id), enc(policy_id)))
    }

    // --- agents ---

    pub fn agents(&mut self) -> Result<Vec<Agent>, String> {
        #[derive(Deserialize)]
        struct R {
            #[serde(default)]
            agents: Vec<Agent>,
        }
        Ok(self.get::<R>("/v1/agents")?.agents)
    }

    /// The agent plus its one-time api key (only shown in this response).
    pub fn create_agent(&mut self, body: &Value) -> Result<(Agent, Option<String>), String> {
        #[derive(Deserialize)]
        struct R {
            agent: Agent,
            #[serde(default)]
            api_key: Option<String>,
        }
        let r = self.send(reqwest::Method::POST, "/v1/agents", Some(body))?;
        let r: R = read_json(r)?;
        Ok((r.agent, r.api_key))
    }

    pub fn update_agent(&mut self, id: &str, body: &Value) -> Result<Patched, String> {
        let r = self.send(reqwest::Method::PATCH, &format!("/v1/agents/{}", enc(id)), Some(body))?;
        // 202 = held for a human (consensus or guardrail approval)
        if r.status() == reqwest::StatusCode::ACCEPTED {
            let v: Value = r.json().unwrap_or(Value::Null);
            let id = ["pending_approval_id", "approval_id", "id"]
                .iter()
                .find_map(|k| v.get(*k).and_then(|x| x.as_str()).map(str::to_string))
                .unwrap_or_default();
            return Ok(Patched::Queued(id));
        }
        check(r).map(|_| Patched::Done)
    }

    pub fn delete_agent(&mut self, id: &str) -> Result<(), String> {
        self.delete(&format!("/v1/agents/{}", enc(id)))
    }
}

fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

fn check(resp: reqwest::blocking::Response) -> Result<reqwest::blocking::Response, String> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let text = resp.text().unwrap_or_default();
    // errors come back as RFC 7807 problem json, pull out something readable
    let msg = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| {
            ["detail", "title", "error", "message"]
                .iter()
                .find_map(|k| v.get(*k).and_then(|m| m.as_str().map(str::to_string)))
        })
        .unwrap_or_else(|| text.chars().take(200).collect());
    Err(format!("{} {}", status.as_u16(), msg).trim().to_string())
}

fn read_json<T: for<'de> Deserialize<'de>>(resp: reqwest::blocking::Response) -> Result<T, String> {
    check(resp)?.json::<T>().map_err(|e| format!("bad response: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lenient_agent_parse() {
        let a: Agent = serde_json::from_str(r#"{"id":"1","name":"ci","auth_method":"api_key","extra":{"x":1}}"#).unwrap();
        assert!(a.is_active);
        assert!(a.vault_ids.is_empty());
        let p: Policy = serde_json::from_str(r#"{"id":"p","secret_path_pattern":"db/**","permissions":["read"],"created_at":"x"}"#).unwrap();
        assert!(!p.is_deny());
        assert_eq!(p.priority, 0);
    }

    #[test]
    fn agent_keys_are_agent_kind() {
        assert_eq!(Credentials::new("x", " ocv_abc ").kind, KeyKind::Agent);
        assert_eq!(Credentials::new("x", "1ck_abc").kind, KeyKind::User);
    }
}
