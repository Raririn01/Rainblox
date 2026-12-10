use std::env;
use std::fs;
use std::time::Duration;

use regex::Regex;
use reqwest::blocking::{Client, Response};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE, COOKIE, ORIGIN, REFERER, SET_COOKIE, USER_AGENT};
use reqwest::Certificate;
use serde::{Deserialize, Serialize};

use crate::accounts::normalize_cookie;

pub const ROBLOX_USER_AGENT: &str = "Roblox/WinInet";
pub const QUICK_LOGIN_CONFIRM_URL: &str = "https://www.roblox.com/crossdevicelogin/ConfirmCode";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RobloxApiError {
    Auth(String),
    RateLimited(String),
    Transient(String),
}

impl std::fmt::Display for RobloxApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RobloxApiError::Auth(m)
            | RobloxApiError::RateLimited(m)
            | RobloxApiError::Transient(m) => write!(f, "{m}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuickLoginSession {
    pub code: String,
    pub private_key: String,
    pub status: String,
    pub expiration_time: String,
    pub account_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthenticatedUser {
    pub id: String,
    pub name: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameInfo {
    pub place_id: String,
    pub universe_id: String,
    pub name: String,
    pub icon_url: String,
}

#[derive(Debug, Clone)]
pub struct ApiBases {
    pub apis: String,
    pub auth: String,
    pub users: String,
    pub games: String,
    pub thumbs: String,
}

impl Default for ApiBases {
    fn default() -> Self {
        Self {
            apis: "https://apis.roblox.com".to_string(),
            auth: "https://auth.roblox.com".to_string(),
            users: "https://users.roblox.com".to_string(),
            games: "https://games.roblox.com".to_string(),
            thumbs: "https://thumbnails.roblox.com".to_string(),
        }
    }
}

pub fn build_http_client(timeout_secs: u64) -> Client {
    build_http_client_opts(timeout_secs, false)
}

pub fn build_http_client_opts(timeout_secs: u64, disable_proxy: bool) -> Client {
    let mut builder = Client::builder().timeout(Duration::from_secs(timeout_secs));
    if disable_proxy {
        builder = builder.no_proxy();
    }
    if let Ok(ca_path) = env::var("SSL_CERT_FILE") {
        let p = ca_path.trim();
        if !p.is_empty() {
            if let Ok(pem) = fs::read(p) {
                if let Ok(cert) = Certificate::from_pem(&pem) {
                    builder = builder.add_root_certificate(cert);
                }
            }
        }
    }
    builder.build().unwrap_or_else(|_| Client::new())
}

#[derive(Clone)]
pub struct RobloxAuthClient {
    client: Client,
    bases: ApiBases,
}

impl Default for RobloxAuthClient {
    fn default() -> Self {
        Self::new()
    }
}

impl RobloxAuthClient {
    pub fn new() -> Self {
        Self {
            client: build_http_client(10),
            bases: ApiBases::default(),
        }
    }

    pub fn with_bases(bases: ApiBases) -> Self {
        let is_loopback = bases.apis.contains("127.0.0.1") || bases.apis.contains("localhost");
        Self {
            client: build_http_client_opts(10, is_loopback),
            bases,
        }
    }

    fn send_post_with_csrf(
        &self,
        url: &str,
        body: &str,
        cookie: Option<&str>,
    ) -> Result<(u16, HeaderMap, String), RobloxApiError> {
        let clean = match cookie {
            Some(c) => {
                let norm = normalize_cookie(c);
                if norm.is_empty() {
                    return Err(RobloxApiError::Auth("Empty .ROBLOSECURITY cookie".to_string()));
                }
                Some(norm)
            }
            None => None,
        };

        let mut csrf = String::new();
        for attempt in 0..2 {
            let mut req = self
                .client
                .post(url)
                .header(REFERER, "https://www.roblox.com/")
                .header(ORIGIN, "https://www.roblox.com")
                .header(USER_AGENT, ROBLOX_USER_AGENT)
                .header(CONTENT_TYPE, "application/json")
                .header(ACCEPT, "application/json");
            if let Some(ref cval) = clean {
                req = req.header(COOKIE, format!(".ROBLOSECURITY={cval}"));
            }
            if !csrf.is_empty() {
                if let Ok(hv) = HeaderValue::from_str(&csrf) {
                    req = req.header("x-csrf-token", hv);
                }
            }
            let resp: Response = req
                .body(body.to_string())
                .send()
                .map_err(|e| RobloxApiError::Transient(format!("Network error contacting Roblox: {e}")))?;

            let status = resp.status().as_u16();
            let headers = resp.headers().clone();
            if status == 403 && attempt == 0 {
                if let Some(tok) = headers
                    .get("x-csrf-token")
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    csrf = tok;
                    continue;
                }
            }
            if status == 429 {
                return Err(RobloxApiError::RateLimited(
                    "Roblox rate limit (HTTP 429) — backing off".to_string(),
                ));
            }
            if status == 401 || status == 403 {
                return Err(RobloxApiError::Auth(format!(
                    "Roblox rejected cookie or CSRF token (HTTP {status})"
                )));
            }
            if status >= 400 {
                return Err(RobloxApiError::Transient(format!(
                    "Roblox HTTP error {status} at {url}"
                )));
            }
            let text = resp.text().unwrap_or_default();
            return Ok((status, headers, text));
        }

        Err(RobloxApiError::Auth(
            "Roblox rejected authentication request after CSRF retry".to_string(),
        ))
    }

    pub fn create_quick_login(&self) -> Result<QuickLoginSession, RobloxApiError> {
        let url = format!("{}/auth-token-service/v1/login/create", self.bases.apis);
        let (_, _, raw) = self.send_post_with_csrf(&url, "{}", None)?;
        let data: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|e| RobloxApiError::Transient(format!("Invalid Quick Login response: {e}")))?;
        let code = data
            .get("code")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let private_key = data
            .get("privateKey")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if code.is_empty() || private_key.is_empty() {
            return Err(RobloxApiError::Transient(
                "Roblox Quick Login did not return code/privateKey".to_string(),
            ));
        }
        Ok(QuickLoginSession {
            code,
            private_key,
            status: data
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("Created")
                .to_string(),
            expiration_time: data
                .get("expirationTime")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            account_name: String::new(),
        })
    }

    pub fn poll_quick_login_status(
        &self,
        code: &str,
        private_key: &str,
    ) -> Result<(String, String, String), RobloxApiError> {
        let url = format!("{}/auth-token-service/v1/login/status", self.bases.apis);
        let body = serde_json::json!({ "code": code, "privateKey": private_key }).to_string();
        let (_, _, raw) = self.send_post_with_csrf(&url, &body, None)?;
        let data: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|e| RobloxApiError::Transient(format!("Invalid status JSON: {e}")))?;
        let status = data
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let account_name = data
            .get("accountName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let exp = data
            .get("expirationTime")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        Ok((status, account_name, exp))
    }

    pub fn cancel_quick_login(&self, code: &str, private_key: &str) {
        if code.is_empty() || private_key.is_empty() {
            return;
        }
        let url = format!("{}/auth-token-service/v1/login/cancel", self.bases.apis);
        let body = serde_json::json!({ "code": code, "privateKey": private_key }).to_string();
        let _ = self.send_post_with_csrf(&url, &body, None);
    }

    pub fn exchange_quick_login(
        &self,
        code: &str,
        private_key: &str,
    ) -> Result<(String, AuthenticatedUser), RobloxApiError> {
        let url = format!("{}/v2/login", self.bases.auth);
        let body = serde_json::json!({
            "ctype": "AuthToken",
            "cvalue": code,
            "password": private_key
        })
        .to_string();
        let (_, headers, raw) = self.send_post_with_csrf(&url, &body, None)?;
        let cookie = extract_roblosecurity_from_headers(&headers).ok_or_else(|| {
            RobloxApiError::Auth("Roblox login response did not include .ROBLOSECURITY cookie".to_string())
        })?;

        if let Ok(data) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(u) = data.get("user") {
                if let (Some(id), Some(name)) = (
                    u.get("id").and_then(|v| {
                        v.as_u64()
                            .map(|n| n.to_string())
                            .or_else(|| v.as_str().map(|s| s.to_string()))
                    }),
                    u.get("name").and_then(|v| v.as_str()),
                ) {
                    let dn = u
                        .get("displayName")
                        .and_then(|v| v.as_str())
                        .unwrap_or(name)
                        .to_string();
                    return Ok((
                        cookie,
                        AuthenticatedUser {
                            id,
                            name: name.to_string(),
                            display_name: dn,
                        },
                    ));
                }
            }
        }
        let user = self.fetch_authenticated_user(&cookie)?;
        Ok((cookie, user))
    }

    pub fn fetch_authenticated_user(&self, cookie: &str) -> Result<AuthenticatedUser, RobloxApiError> {
        let clean = normalize_cookie(cookie);
        if clean.is_empty() {
            return Err(RobloxApiError::Auth("Empty .ROBLOSECURITY cookie".to_string()));
        }
        let url = format!("{}/v1/users/authenticated", self.bases.users);
        let resp = self
            .client
            .get(&url)
            .header(COOKIE, format!(".ROBLOSECURITY={clean}"))
            .header(USER_AGENT, ROBLOX_USER_AGENT)
            .header(ACCEPT, "application/json")
            .send()
            .map_err(|e| RobloxApiError::Transient(format!("Network error checking user: {e}")))?;

        let status = resp.status().as_u16();
        if status == 401 || status == 403 {
            return Err(RobloxApiError::Auth(format!(
                "Cookie expired or invalid (HTTP {status})"
            )));
        }
        if status >= 400 {
            return Err(RobloxApiError::Transient(format!("User check HTTP {status}")));
        }
        let raw = resp.text().unwrap_or_default();
        let data: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|e| RobloxApiError::Transient(format!("Invalid JSON from users API: {e}")))?;
        let id = data
            .get("id")
            .and_then(|v| {
                v.as_u64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_str().map(|s| s.to_string()))
            })
            .unwrap_or_default();
        let name = data
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if id.is_empty() || name.is_empty() {
            return Err(RobloxApiError::Auth(
                "Unexpected response from users API (cookie may be invalid)".to_string(),
            ));
        }
        let display_name = data
            .get("displayName")
            .and_then(|v| v.as_str())
            .unwrap_or(&name)
            .to_string();
        Ok(AuthenticatedUser {
            id,
            name,
            display_name,
        })
    }

    pub fn fetch_auth_ticket(&self, cookie: &str) -> Result<String, RobloxApiError> {
        let url = format!("{}/v1/authentication-ticket", self.bases.auth);
        let (_, headers, _) = self.send_post_with_csrf(&url, "", Some(cookie))?;
        let ticket = headers
            .get("rbx-authentication-ticket")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if ticket.is_empty() {
            return Err(RobloxApiError::Auth(
                "Roblox did not return rbx-authentication-ticket (cookie expired or blocked)"
                    .to_string(),
            ));
        }
        Ok(ticket)
    }

    pub fn resolve_share_link(&self, cookie: &str, code: &str) -> (String, String) {
        if code.trim().is_empty() {
            return (String::new(), String::new());
        }
        let url = format!("{}/sharelinks/v1/resolve-link", self.bases.apis);
        let body = serde_json::json!({ "linkId": code, "linkType": "Server" }).to_string();
        let Ok((_, _, raw)) = self.send_post_with_csrf(&url, &body, Some(cookie)) else {
            return (String::new(), String::new());
        };
        let Ok(data) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return (String::new(), String::new());
        };
        if let Some(invite) = data.get("privateServerInviteData") {
            let pid = invite
                .get("placeId")
                .and_then(|v| {
                    v.as_u64()
                        .map(|n| n.to_string())
                        .or_else(|| v.as_str().map(|s| s.to_string()))
                })
                .unwrap_or_default();
            let lc = invite
                .get("linkCode")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            return (pid, lc);
        }
        (String::new(), String::new())
    }

    pub fn fetch_game_info(&self, place_id: &str) -> Result<GameInfo, String> {
        let pid = place_id.trim();
        if pid.is_empty() || !pid.chars().all(|c| c.is_ascii_digit()) {
            return Err(format!("Invalid place_id '{place_id}': must contain digits only"));
        }
        let mut universe_id = String::new();
        let mut name = String::new();
        let mut icon_url = String::new();

        let u_url = format!("{}/universes/v1/places/{pid}/universe", self.bases.apis);
        if let Ok(resp) = self
            .client
            .get(&u_url)
            .header(USER_AGENT, ROBLOX_USER_AGENT)
            .header(ACCEPT, "application/json")
            .send()
        {
            if let Ok(u_data) = resp.json::<serde_json::Value>() {
                if let Some(uid) = u_data.get("universeId").and_then(|v| {
                    v.as_u64()
                        .map(|n| n.to_string())
                        .or_else(|| v.as_str().map(|s| s.to_string()))
                }) {
                    universe_id = uid;
                }
            }
        }

        if !universe_id.is_empty() {
            let g_url = format!("{}/v1/games?universeIds={universe_id}", self.bases.games);
            if let Ok(resp) = self
                .client
                .get(&g_url)
                .header(USER_AGENT, ROBLOX_USER_AGENT)
                .header(ACCEPT, "application/json")
                .send()
            {
                if let Ok(g_data) = resp.json::<serde_json::Value>() {
                    if let Some(n) = g_data
                        .get("data")
                        .and_then(|d| d.get(0))
                        .and_then(|item| item.get("name"))
                        .and_then(|v| v.as_str())
                    {
                        name = n.trim().to_string();
                    }
                }
            }

            let i_url = format!(
                "{}/v1/games/icons?universeIds={universe_id}&size=150x150&format=Png&isCircular=false",
                self.bases.thumbs
            );
            if let Ok(resp) = self
                .client
                .get(&i_url)
                .header(USER_AGENT, ROBLOX_USER_AGENT)
                .header(ACCEPT, "application/json")
                .send()
            {
                if let Ok(i_data) = resp.json::<serde_json::Value>() {
                    if let Some(item) = i_data.get("data").and_then(|d| d.get(0)) {
                        if item.get("state").and_then(|v| v.as_str()) == Some("Completed") {
                            if let Some(u) = item.get("imageUrl").and_then(|v| v.as_str()) {
                                icon_url = u.trim().to_string();
                            }
                        }
                    }
                }
            }
        }

        Ok(GameInfo {
            place_id: pid.to_string(),
            universe_id,
            name: if name.is_empty() {
                format!("Place {pid}")
            } else {
                name
            },
            icon_url,
        })
    }
}

pub fn extract_roblosecurity_from_headers(headers: &HeaderMap) -> Option<String> {
    let re = Regex::new(r"\.ROBLOSECURITY=([^;\r\n]+)").ok()?;
    for val in headers.get_all(SET_COOKIE) {
        if let Ok(s) = val.to_str() {
            if let Some(cap) = re.captures(s) {
                let norm = normalize_cookie(cap.get(1)?.as_str());
                if !norm.is_empty() {
                    return Some(norm);
                }
            }
        }
    }
    None
}

pub fn send_discord_webhook(
    webhook_url: &str,
    title: &str,
    description: &str,
    color: u32,
) -> Result<(), String> {
    let url = webhook_url.trim();
    if !url.starts_with("https://discord.com/api/webhooks/")
        && !url.starts_with("https://discordapp.com/api/webhooks/")
    {
        return Err(
            "Invalid Discord Webhook URL (must start with https://discord.com/api/webhooks/)"
                .to_string(),
        );
    }
    let client = build_http_client(6);
    let payload = serde_json::json!({
        "username": "Rainblox Watchdog",
        "embeds": [{
            "title": title.chars().take(256).collect::<String>(),
            "description": description.chars().take(2000).collect::<String>(),
            "color": color
        }]
    });
    let resp = client
        .post(url)
        .header(USER_AGENT, "Rainblox/2.0")
        .json(&payload)
        .send()
        .map_err(|e| e.to_string())?;
    let code = resp.status().as_u16();
    if code >= 400 {
        return Err(format!("Discord HTTP {code}"));
    }
    Ok(())
}
