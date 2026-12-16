use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use chrono::Local;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::accounts::AccountProfile;
use crate::config::{normalize_config, AppConfig, APP_VERSION};
use crate::win32::{protect_secret, unprotect_secret};
use crate::workspaces::WorkspaceProfile;

const BACKUP_FORMAT_TAG: &str = "RAINBLOX_ENC_BACKUP";
const BACKUP_VERSION: u32 = 1;
const PBKDF2_ITERATIONS: u32 = 100_000;
const MAX_IMPORT_BYTES: usize = 2 * 1024 * 1024;

// --- Pure-Rust FIPS 180-4 SHA-256, RFC 2104 HMAC-SHA256, PBKDF2-HMAC-SHA256, RFC 8439 ChaCha20 ---

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let digest = sha256(key);
        k_block[..32].copy_from_slice(&digest);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut i_pad = [0x36u8; 64];
    let mut o_pad = [0x5cu8; 64];
    for i in 0..64 {
        i_pad[i] ^= k_block[i];
        o_pad[i] ^= k_block[i];
    }

    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&i_pad);
    inner.extend_from_slice(msg);
    let inner_hash = sha256(&inner);

    let mut outer = Vec::with_capacity(64 + 32);
    outer.extend_from_slice(&o_pad);
    outer.extend_from_slice(&inner_hash);
    sha256(&outer)
}

fn pbkdf2_hmac_sha256_64(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 64] {
    let mut out = [0u8; 64];
    for block_idx in 1u32..=2 {
        let mut msg = Vec::with_capacity(salt.len() + 4);
        msg.extend_from_slice(salt);
        msg.extend_from_slice(&block_idx.to_be_bytes());
        let mut u = hmac_sha256(password, &msg);
        let mut t = u;
        for _ in 1..iterations {
            u = hmac_sha256(password, &u);
            for (dst, src) in t.iter_mut().zip(u.iter()) {
                *dst ^= *src;
            }
        }
        let start = ((block_idx - 1) as usize) * 32;
        out[start..start + 32].copy_from_slice(&t);
    }
    out
}

#[inline]
fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(12);
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(7);
}

fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut init = [0u32; 16];
    init[0] = 0x61707865;
    init[1] = 0x3320646e;
    init[2] = 0x79622d32;
    init[3] = 0x6b206574;
    for i in 0..8 {
        init[4 + i] = u32::from_le_bytes([key[i * 4], key[i * 4 + 1], key[i * 4 + 2], key[i * 4 + 3]]);
    }
    init[12] = counter;
    for i in 0..3 {
        init[13 + i] = u32::from_le_bytes([
            nonce[i * 4],
            nonce[i * 4 + 1],
            nonce[i * 4 + 2],
            nonce[i * 4 + 3],
        ]);
    }
    let mut working = init;
    for _ in 0..10 {
        quarter_round(&mut working, 0, 4, 8, 12);
        quarter_round(&mut working, 1, 5, 9, 13);
        quarter_round(&mut working, 2, 6, 10, 14);
        quarter_round(&mut working, 3, 7, 11, 15);
        quarter_round(&mut working, 0, 5, 10, 15);
        quarter_round(&mut working, 1, 6, 11, 12);
        quarter_round(&mut working, 2, 7, 8, 13);
        quarter_round(&mut working, 3, 4, 9, 14);
    }
    let mut out = [0u8; 64];
    for i in 0..16 {
        let w = working[i].wrapping_add(init[i]);
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

fn chacha20_xor(key: &[u8; 32], nonce: &[u8; 12], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut counter = 1u32;
    for chunk in data.chunks(64) {
        let ks = chacha20_block(key, counter, nonce);
        for (i, &b) in chunk.iter().enumerate() {
            out.push(b ^ ks[i]);
        }
        counter = counter.wrapping_add(1);
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// --- Backup Bundle & Encrypted Envelope ---

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupBundle {
    pub app_version: String,
    pub created_at: String,
    pub include_cookies: bool,
    pub config: AppConfig,
    pub workspaces: Vec<WorkspaceProfile>,
    pub accounts_metadata: Vec<AccountProfile>,
}

impl Default for BackupBundle {
    fn default() -> Self {
        Self {
            app_version: APP_VERSION.to_string(),
            created_at: Local::now().to_rfc3339(),
            include_cookies: false,
            config: AppConfig::default(),
            workspaces: Vec::new(),
            accounts_metadata: Vec::new(),
        }
    }
}

impl BackupBundle {
    pub fn sanitized(mut self) -> Self {
        self.config = normalize_config(self.config);
        for ws in &mut self.workspaces {
            ws.config = normalize_config(ws.config.clone());
        }
        for acc in &mut self.accounts_metadata {
            acc.normalize();
            if !self.include_cookies {
                acc.encrypted_cookie.clear();
            }
        }
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedBackupEnvelope {
    pub format: String,
    pub version: u32,
    pub mode: String, // "password" | "dpapi"
    #[serde(default)]
    pub kdf: String,
    #[serde(default)]
    pub iterations: u32,
    #[serde(default)]
    pub salt_b64: String,
    #[serde(default)]
    pub nonce_b64: String,
    pub ciphertext_b64: String,
    #[serde(default)]
    pub mac_b64: String,
}

fn mac_input(format: &str, version: u32, mode: &str, salt_b64: &str, nonce_b64: &str, ct_b64: &str) -> Vec<u8> {
    format!("{format}|{version}|{mode}|{salt_b64}|{nonce_b64}|{ct_b64}").into_bytes()
}

pub fn export_encrypted_backup_password(
    bundle: &BackupBundle,
    password: &str,
) -> Result<String, String> {
    if password.chars().count() < 4 {
        return Err("Password must be at least 4 characters".to_string());
    }
    let clean = bundle.clone().sanitized();
    let plain = serde_json::to_vec(&clean).map_err(|e| e.to_string())?;

    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut salt);
    rand::thread_rng().fill_bytes(&mut nonce);

    let derived = pbkdf2_hmac_sha256_64(password.as_bytes(), &salt, PBKDF2_ITERATIONS);
    let mut enc_key = [0u8; 32];
    let mut mac_key = [0u8; 32];
    enc_key.copy_from_slice(&derived[..32]);
    mac_key.copy_from_slice(&derived[32..]);

    let ct = chacha20_xor(&enc_key, &nonce, &plain);
    let salt_b64 = B64.encode(salt);
    let nonce_b64 = B64.encode(nonce);
    let ciphertext_b64 = B64.encode(&ct);
    let mac = hmac_sha256(
        &mac_key,
        &mac_input(
            BACKUP_FORMAT_TAG,
            BACKUP_VERSION,
            "password",
            &salt_b64,
            &nonce_b64,
            &ciphertext_b64,
        ),
    );
    let env = EncryptedBackupEnvelope {
        format: BACKUP_FORMAT_TAG.to_string(),
        version: BACKUP_VERSION,
        mode: "password".to_string(),
        kdf: "PBKDF2-HMAC-SHA256".to_string(),
        iterations: PBKDF2_ITERATIONS,
        salt_b64,
        nonce_b64,
        ciphertext_b64,
        mac_b64: B64.encode(mac),
    };
    serde_json::to_string_pretty(&env).map_err(|e| e.to_string())
}

pub fn import_encrypted_backup_password(raw: &str, password: &str) -> Result<BackupBundle, String> {
    if raw.len() > MAX_IMPORT_BYTES {
        return Err("Backup file exceeds 2 MB limit".to_string());
    }
    let env: EncryptedBackupEnvelope =
        serde_json::from_str(raw).map_err(|e| format!("Invalid encrypted backup JSON: {e}"))?;
    if env.format != BACKUP_FORMAT_TAG || env.mode != "password" {
        return Err("Unsupported backup format or encryption mode".to_string());
    }
    let iterations = env.iterations.clamp(10_000, 1_000_000);
    let salt = B64
        .decode(env.salt_b64.as_bytes())
        .map_err(|_| "Invalid backup salt".to_string())?;
    let nonce_vec = B64
        .decode(env.nonce_b64.as_bytes())
        .map_err(|_| "Invalid backup nonce".to_string())?;
    if nonce_vec.len() != 12 {
        return Err("Invalid nonce length".to_string());
    }
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&nonce_vec);

    let ct = B64
        .decode(env.ciphertext_b64.as_bytes())
        .map_err(|_| "Invalid backup ciphertext".to_string())?;
    let expected_mac = B64
        .decode(env.mac_b64.as_bytes())
        .map_err(|_| "Invalid backup MAC".to_string())?;

    let derived = pbkdf2_hmac_sha256_64(password.as_bytes(), &salt, iterations);
    let mut enc_key = [0u8; 32];
    let mut mac_key = [0u8; 32];
    enc_key.copy_from_slice(&derived[..32]);
    mac_key.copy_from_slice(&derived[32..]);

    let computed_mac = hmac_sha256(
        &mac_key,
        &mac_input(
            &env.format,
            env.version,
            &env.mode,
            &env.salt_b64,
            &env.nonce_b64,
            &env.ciphertext_b64,
        ),
    );
    if !constant_time_eq(&computed_mac, &expected_mac) {
        return Err("Wrong password or tampered backup file (HMAC mismatch)".to_string());
    }

    let plain = chacha20_xor(&enc_key, &nonce, &ct);
    let bundle: BackupBundle = serde_json::from_slice(&plain)
        .map_err(|e| format!("Corrupted decrypted backup payload: {e}"))?;
    Ok(bundle.sanitized())
}

pub fn export_encrypted_backup_dpapi(bundle: &BackupBundle) -> Result<String, String> {
    let clean = bundle.clone().sanitized();
    let plain = serde_json::to_string(&clean).map_err(|e| e.to_string())?;
    let protected = protect_secret(&plain)?;
    let env = EncryptedBackupEnvelope {
        format: BACKUP_FORMAT_TAG.to_string(),
        version: BACKUP_VERSION,
        mode: "dpapi".to_string(),
        kdf: "Win32-DPAPI".to_string(),
        iterations: 0,
        salt_b64: String::new(),
        nonce_b64: String::new(),
        ciphertext_b64: protected,
        mac_b64: String::new(),
    };
    serde_json::to_string_pretty(&env).map_err(|e| e.to_string())
}

pub fn import_encrypted_backup_dpapi(raw: &str) -> Result<BackupBundle, String> {
    if raw.len() > MAX_IMPORT_BYTES {
        return Err("Backup file exceeds 2 MB limit".to_string());
    }
    let env: EncryptedBackupEnvelope =
        serde_json::from_str(raw).map_err(|e| format!("Invalid encrypted backup JSON: {e}"))?;
    if env.format != BACKUP_FORMAT_TAG || env.mode != "dpapi" {
        return Err("Unsupported backup format or DPAPI mode".to_string());
    }
    let plain = unprotect_secret(&env.ciphertext_b64)?;
    let bundle: BackupBundle = serde_json::from_str(&plain)
        .map_err(|e| format!("Invalid decrypted DPAPI backup payload: {e}"))?;
    Ok(bundle.sanitized())
}

pub fn inspect_backup_envelope(raw: &str) -> Option<EncryptedBackupEnvelope> {
    let env: EncryptedBackupEnvelope = serde_json::from_str(raw).ok()?;
    if env.format == BACKUP_FORMAT_TAG {
        Some(env)
    } else {
        None
    }
}

// --- Import Safety Validator ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafetyLevel {
    Safe,
    Warning,
    Blocked,
}

#[derive(Debug, Clone)]
pub struct SafetyFinding {
    pub level: SafetyLevel,
    pub field: String,
    pub message_th: String,
    pub message_en: String,
}

#[derive(Debug, Clone)]
pub struct ImportValidationReport {
    pub level: SafetyLevel,
    pub findings: Vec<SafetyFinding>,
}

impl ImportValidationReport {
    pub fn empty_safe() -> Self {
        Self {
            level: SafetyLevel::Safe,
            findings: Vec::new(),
        }
    }

    pub fn push(&mut self, level: SafetyLevel, field: impl Into<String>, th: impl Into<String>, en: impl Into<String>) {
        if level == SafetyLevel::Blocked
            || (level == SafetyLevel::Warning && self.level == SafetyLevel::Safe)
        {
            self.level = level;
        }
        self.findings.push(SafetyFinding {
            level,
            field: field.into(),
            message_th: th.into(),
            message_en: en.into(),
        });
    }

    pub fn merge(&mut self, other: ImportValidationReport) {
        for f in other.findings {
            self.push(f.level, f.field, f.message_th, f.message_en);
        }
    }

    pub fn is_allowed(&self) -> bool {
        self.level != SafetyLevel::Blocked
    }
}

pub fn validate_raw_import_file(raw: &str) -> ImportValidationReport {
    let mut rep = ImportValidationReport::empty_safe();
    if raw.len() > MAX_IMPORT_BYTES {
        rep.push(
            SafetyLevel::Blocked,
            "file_size",
            "ไฟล์มีขนาดใหญ่เกิน 2 MB — ปฏิเสธเพื่อความปลอดภัย",
            "Import file exceeds 2 MB limit",
        );
        return rep;
    }
    if serde_json::from_str::<serde_json::Value>(raw).is_err() {
        rep.push(
            SafetyLevel::Blocked,
            "json",
            "โครงสร้าง JSON ไม่ถูกต้อง",
            "Invalid JSON structure",
        );
        return rep;
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("_|warning:-do-not-share-this.|_") {
        rep.push(
            SafetyLevel::Blocked,
            "cookie_leak",
            "ตรวจพบ Cookie แบบไม่เข้ารหัสในไฟล์ — ปฏิเสธการนำเข้าเพื่อป้องกันการรั่วไหล",
            "Plaintext .ROBLOSECURITY cookie detected inside unencrypted JSON",
        );
    }
    rep
}

fn check_private_server_field(rep: &mut ImportValidationReport, field: &str, value: &str) {
    let v = value.trim();
    if v.is_empty() {
        return;
    }
    if v.chars().any(|c| c.is_control()) {
        rep.push(
            SafetyLevel::Blocked,
            field,
            "พบอักขระควบคุมต้องห้ามในลิงก์ Private Server",
            "Control characters detected in Private Server URL",
        );
        return;
    }
    let lower = v.to_ascii_lowercase();
    for bad in ["javascript:", "file://", "data:", "vbscript:", "cmd:", "powershell:"] {
        if lower.contains(bad) {
            rep.push(
                SafetyLevel::Blocked,
                field,
                format!("พบสคีมอันตราย ({bad}) ใน {field}"),
                format!("Dangerous URI scheme ({bad}) in {field}"),
            );
            return;
        }
    }
    if v.contains("://") {
        match Url::parse(v) {
            Ok(parsed) => {
                if parsed.scheme() != "https" {
                    rep.push(
                        SafetyLevel::Blocked,
                        field,
                        "ลิงก์ Private Server ต้องใช้ https:// เท่านั้น",
                        "Private Server URL must use https://",
                    );
                } else {
                    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
                    if host != "roblox.com" && !host.ends_with(".roblox.com") && host != "ro.blox.com" {
                        rep.push(
                            SafetyLevel::Warning,
                            field,
                            format!("โดเมน Private Server ไม่ใช่ roblox.com ({host})"),
                            format!("Private Server URL points to non-Roblox host ({host})"),
                        );
                    }
                }
            }
            Err(_) => {
                rep.push(
                    SafetyLevel::Warning,
                    field,
                    "รูปแบบ URL Private Server ไม่สมบูรณ์",
                    "Malformed Private Server URL",
                );
            }
        }
    }
}

pub fn validate_config_safety(cfg: &AppConfig) -> ImportValidationReport {
    let mut rep = ImportValidationReport::empty_safe();

    if !cfg.place_id.trim().is_empty() && !cfg.place_id.trim().chars().all(|c| c.is_ascii_digit()) {
        rep.push(
            SafetyLevel::Blocked,
            "place_id",
            "Place ID ต้องเป็นตัวเลขเท่านั้น",
            "Place ID must contain digits only",
        );
    }

    let webhook = cfg.discord_webhook_url.trim();
    if !webhook.is_empty() {
        match Url::parse(webhook) {
            Ok(u) => {
                let host = u.host_str().unwrap_or("").to_ascii_lowercase();
                let is_discord_host = matches!(
                    host.as_str(),
                    "discord.com" | "discordapp.com" | "ptb.discord.com" | "canary.discord.com"
                );
                if u.scheme() != "https" || !is_discord_host || !u.path().starts_with("/api/webhooks/") {
                    rep.push(
                        SafetyLevel::Blocked,
                        "discord_webhook_url",
                        "Discord Webhook URL ต้องเป็น https://discord.com/api/webhooks/...",
                        "Discord Webhook URL must target https://discord.com/api/webhooks/...",
                    );
                }
            }
            Err(_) => {
                rep.push(
                    SafetyLevel::Blocked,
                    "discord_webhook_url",
                    "รูปแบบ Discord Webhook URL ไม่ถูกต้อง",
                    "Invalid Discord Webhook URL",
                );
            }
        }
    }

    check_private_server_field(&mut rep, "private_server_url", &cfg.private_server_url);
    for (idx, p) in cfg.game_presets.iter().enumerate() {
        if !p.place_id.trim().is_empty() && !p.place_id.trim().chars().all(|c| c.is_ascii_digit()) {
            rep.push(
                SafetyLevel::Blocked,
                format!("game_presets[{idx}].place_id"),
                format!("Preset '{}' มี Place ID ไม่ถูกต้อง", p.name),
                format!("Preset '{}' has non-numeric Place ID", p.name),
            );
        }
        check_private_server_field(
            &mut rep,
            &format!("game_presets[{idx}].private_server_url"),
            &p.private_server_url,
        );
    }

    if cfg.relaunch_cooldown_sec < 10 {
        rep.push(
            SafetyLevel::Warning,
            "relaunch_cooldown_sec",
            "Relaunch Cooldown ต่ำกว่า 10 วินาที อาจทำให้ติด Rate Limit 429",
            "Relaunch cooldown below 10s may trigger Roblox HTTP 429 rate limits",
        );
    }
    if cfg.join_timeout_sec < 20 {
        rep.push(
            SafetyLevel::Warning,
            "join_timeout_sec",
            "Join Timeout ต่ำกว่า 20 วินาที อาจตัดเกมก่อนโหลดเสร็จ",
            "Join timeout below 20s may interrupt slow launches",
        );
    }

    rep
}

pub fn validate_backup_bundle(bundle: &BackupBundle) -> ImportValidationReport {
    let mut rep = validate_config_safety(&bundle.config);

    for (idx, ws) in bundle.workspaces.iter().enumerate() {
        if ws.id.contains("..") || ws.id.contains('/') || ws.id.contains('\\') {
            rep.push(
                SafetyLevel::Blocked,
                format!("workspaces[{idx}].id"),
                "ชื่อ ID ของ Workspace มีอักขระ path traversal ต้องห้าม",
                "Workspace ID contains invalid path traversal characters",
            );
        }
        rep.merge(validate_config_safety(&ws.config));
    }

    for (idx, acc) in bundle.accounts_metadata.iter().enumerate() {
        if !acc.place_id.trim().is_empty()
            && !acc.place_id.trim().chars().all(|c| c.is_ascii_digit())
        {
            rep.push(
                SafetyLevel::Blocked,
                format!("accounts[{idx}].place_id"),
                "บัญชีมี Place ID ไม่ใช่ตัวเลข",
                "Account has non-numeric Place ID",
            );
        }
        check_private_server_field(
            &mut rep,
            &format!("accounts[{idx}].private_server_url"),
            &acc.private_server_url,
        );
    }

    if bundle.include_cookies {
        rep.push(
            SafetyLevel::Warning,
            "include_cookies",
            "ไฟล์ Backup นี้มีข้อมูล Cookie รวมอยู่ด้วย (ควรนำเข้าเฉพาะไฟล์ที่คุณสร้างเอง)",
            "This backup contains account cookies; restore only from your own trusted backups",
        );
    }

    rep
}
