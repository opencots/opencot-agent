// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
// Modified 2026-12-23 by OpenCoT Agent contributors for opt-in offline authorization and durable rotation.
// Modified 2026-12-22 by OpenCoT Agent contributors for per-turn media inputs.
// Modified 2026-12-22 by OpenCoT Agent contributors for the auth.opencot.ai issuer migration.
// Modified 2026-12-21 by OpenCoT Agent contributors for portal login, isolated identities and wallet queries.

// Modified 2026-12-23 by OpenCoT Agent contributors for provider-bound OIDC sessions.
//! Local account bridge. Separate from the agent RPC router:
//! no model tool, remote message or renderer can supply an actor identity.
mod drive;
use crate::storage::credentials::{self, Scope};
use anyhow::{Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use reqwest::{Url, blocking::Client};
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::ExitCode,
    time::{Duration, Instant},
};
use uuid::Uuid;

fn dev() -> bool {
    agent() || std::env::var("OPENCOT_CLOUD_LOGIN").as_deref() == Ok("dev")
}
pub(crate) fn agent() -> bool {
    matches!(
        std::env::var("OPENCOT_CLOUD_LOGIN").as_deref(),
        Ok("agent" | "agent-service")
    )
}
fn cloud_store() -> &'static str {
    match std::env::var("OPENCOT_CLOUD_LOGIN").as_deref() {
        Ok("agent-service") => "agent-service.sqlite",
        Ok("agent") => "agent-id.sqlite",
        _ => "cloud-dev.sqlite",
    }
}
const AGENT_ISSUER: &str = "https://auth.opencot.ai/realms/opencot-dev";
// Local DPAPI entropy only, never an allowed network endpoint or token issuer.
const LEGACY_AGENT_BINDING: &str = "https://id.opencot.ai/realms/opencot-dev";

fn issuer() -> &'static str {
    if agent() {
        AGENT_ISSUER
    } else if dev() {
        "https://dev.opencot.ai/realms/opencot-dev"
    } else {
        "http://127.0.0.1:18080/realms/opencot"
    }
}
// The desktop's Windows credential context predates its current OAuth issuer.
// Opting in to desktop billing never changes the Agent identity or device store.
const DESKTOP_CONTEXT: &str = "https://dev.opencot.ai/realms/opencot-dev";
const DESKTOP: &str = "opencot-desktop";
const AGENT: &str = "opencot-agent";

// Sessions created before 0.9.3 were issued to the desktop client. Keep
// their issuer-bound storage and use that client only for refresh/logout.
fn session_client(session: &Value) -> Result<&'static str> {
    match session.get("clientId") {
        None => Ok(DESKTOP),
        Some(v) if v == DESKTOP => Ok(DESKTOP),
        Some(v) if v == AGENT => Ok(AGENT),
        _ => Err(anyhow!("unknown session client")),
    }
}

pub fn dispatch(args: &[String]) -> ExitCode {
    let response = run(args).unwrap_or_else(|_| json!({"error":"unavailable"}));
    println!("{response}");
    if response.get("error").is_some() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("missing field"))
}

fn random() -> Result<String> {
    let mut data = [0; 32];
    SystemRandom::new()
        .fill(&mut data)
        .map_err(|_| anyhow!("rng"))?;
    Ok(B64.encode(data))
}

#[derive(Debug, PartialEq)]
enum LoginResult {
    Code(String),
    Denied,
    Failed,
}

fn parse_callback(line: &str, state: &str) -> Result<LoginResult> {
    let target = line
        .trim_end()
        .strip_prefix("GET /callback?")
        .and_then(|s| s.strip_suffix(" HTTP/1.1"))
        .ok_or_else(|| anyhow!("callback"))?;
    let url = Url::parse(&format!("http://127.0.0.1/callback?{target}"))?;
    let mut values = std::collections::HashMap::new();
    for (k, v) in url.query_pairs() {
        ensure!(values.insert(k, v).is_none(), "duplicate");
    }
    ensure!(
        values.get("state").map(|s| s.as_ref()) == Some(state)
            && values.get("iss").map(|s| s.as_ref()) == Some(issuer()),
        "callback mismatch"
    );
    if let Some(error) = values.get("error") {
        ensure!(!values.contains_key("code"), "ambiguous result");
        return Ok(if error == "access_denied" {
            LoginResult::Denied
        } else {
            LoginResult::Failed
        });
    }
    Ok(LoginResult::Code(values
        .get("code")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("code"))?
        .to_string()))
}

fn login_portal(site: &str, params: &str) -> Result<Url> {
    ensure!(
        matches!(site, "https://dev.opencot.ai" | "https://opencot.ai"),
        "invalid login site"
    );
    let mut url = Url::parse(&format!("{site}/agent/authorize"))?;
    url.set_fragment(Some(params));
    Ok(url)
}

fn callback_response(port: Option<u16>) -> String {
    let common = "Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; frame-ancestors 'none'\r\nConnection: close\r\n";
    if let Some(p) = port.filter(|n| *n >= 1024) {
        return format!("HTTP/1.1 303 See Other\r\n{common}Location: http://127.0.0.1:{p}/#account-return\r\nContent-Length: 0\r\n\r\n");
    }
    format!("HTTP/1.1 200 OK\r\n{common}Content-Type: text/plain; charset=utf-8\r\n\r\n请返回 OpenCoT Agent 查看授权结果。")
}

fn read_redirect(stream: &std::net::TcpStream, addr: std::net::SocketAddr, state: &str) -> Result<LoginResult> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut lines = BufReader::new(stream.take(16384)).lines();
    let code = parse_callback(&lines.next().ok_or_else(|| anyhow!("invalid callback"))??, state)?;
    let mut host = false;
    for line in lines {
        let line = line?;
        if line.is_empty() {
            ensure!(host, "host");
            return Ok(code);
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("host") {
                ensure!(!host && v.trim() == addr.to_string(), "host");
                host = true;
            }
        }
    }
    Err(anyhow!("incomplete callback"))
}

// Retry only connection establishment, not an ambiguous code redemption.
fn exchange(req: reqwest::blocking::RequestBuilder) -> Result<reqwest::blocking::Response> {
    let retry = req.try_clone();
    match req.send() {
        Err(e) if e.is_connect() && retry.is_some() => {
            std::thread::sleep(Duration::from_millis(350));
            Ok(retry.unwrap().send()?)
        }
        other => Ok(other?),
    }
}

fn contract(realm: &str, doc: &Value) -> Result<String> {
    ensure!(doc["issuer"] == realm, "unexpected issuer");
    for (key, leaf) in [("authorization_endpoint","auth"), ("token_endpoint","token"),
        ("jwks_uri","certs"), ("userinfo_endpoint","userinfo")] {
        ensure!(doc[key] == format!("{realm}/protocol/openid-connect/{leaf}"), "unexpected endpoint");
    }
    let provider = doc.get("opencot_provider").map_or(Some("legacy"), Value::as_str);
    ensure!(matches!(provider, Some("legacy" | "casdoor")), "unexpected provider");
    Ok(provider.unwrap().to_string())
}

fn provider(client: &Client, realm: &str) -> Result<String> {
    if realm != AGENT_ISSUER { return Ok("legacy".into()); }
    let doc: Value = exchange(client.get(format!("{realm}/.well-known/openid-configuration")))?
        .error_for_status()?.json()?;
    contract(realm, &doc)
}

fn same_provider(client: &Client, realm: &str, session: &Value) -> Result<bool> {
    Ok(session["provider"].as_str().unwrap_or("legacy") == provider(client, realm)?)
}

fn authorize(client: &Client) -> Result<Option<Value>> {
    let realm = issuer();
    let client_id = if agent() { AGENT } else { DESKTOP };
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let redirect = format!("http://{addr}/callback");
    let (state, nonce, verifier) = (random()?, random()?, random()?);
    let challenge = B64.encode(Sha256::digest(verifier.as_bytes()));
    let mut auth = Url::parse(&format!("{realm}/protocol/openid-connect/auth"))?;
    auth.query_pairs_mut().extend_pairs([
        ("client_id", client_id),
        ("scope", if client_id == AGENT { "openid profile offline_access" } else { "openid profile" }),
        ("response_type", "code"),
        ("redirect_uri", &redirect),
        ("state", &state),
        ("nonce", &nonce),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
        ("prompt", if agent() { "consent" } else { "login" }),
    ]);
    if agent() {
        let site = std::env::var("OPENCOT_AGENT_LOGIN_SITE")
            .unwrap_or_else(|_| "https://dev.opencot.ai".into());
        auth = login_portal(&site, auth.query().ok_or_else(|| anyhow!("query"))?)?;
    }
    println!("{}", json!({"loginUrl":auth.as_str()}));
    std::io::stdout().flush()?;
    listener.set_nonblocking(true)?;
    let start = Instant::now();
    let (mut stream, code) = loop {
        ensure!(start.elapsed() < Duration::from_secs(if agent() { 300 } else { 120 }), "timeout");
        match listener.accept() {
            Ok((mut s, _)) => {
                // Browsers can speculatively open and drop an empty socket.
                // Only a complete response matching this login consumes it.
                if let Ok(code) = read_redirect(&s, addr, &state) {
                    break (s, code);
                }
                let _ = s.write_all(b"HTTP/1.1 400 Bad Request\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50))
            }
            Err(e) => return Err(e.into()),
        }
    };
    // The console port is supplied locally, never by the website or callback.
    let port = if agent() {
        std::env::var("OPENCOT_AGENT_RETURN_PORT").ok().and_then(|v| v.parse().ok())
    } else { None };
    stream.write_all(callback_response(port).as_bytes())?;
    drop(stream);
    let code = match code {
        LoginResult::Code(code) => code,
        LoginResult::Denied => return Ok(None),
        LoginResult::Failed => return Err(anyhow!("authorization failed")),
    };
    let backend = provider(client, realm)?;
    let tokens: Value = exchange(client
        .post(format!("{realm}/protocol/openid-connect/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("redirect_uri", &redirect),
            ("code", &code),
            ("code_verifier", &verifier),
        ]))?
        .error_for_status()?
        .json()?;
    let jwt = field(&tokens, "id_token")?;
    let kid = decode_header(jwt)?.kid.ok_or_else(|| anyhow!("kid"))?;
    let keys: JwkSet = exchange(client.get(format!("{realm}/protocol/openid-connect/certs")))?
        .error_for_status()?
        .json()?;
    let key = DecodingKey::from_jwk(keys.find(&kid).ok_or_else(|| anyhow!("kid"))?)?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&[issuer()]);
    validation.set_audience(&[client_id]);
    validation.set_required_spec_claims(&["iss", "aud", "exp", "sub"]);
    validation.leeway = 0;
    let claims = decode::<Value>(jwt, &key, &validation)?.claims;
    ensure!(
        field(&claims, "nonce")? == nonce && field(&claims, "azp")? == client_id,
        "invalid id"
    );
    let access = field(&tokens, "access_token")?;
    let profile: Value = exchange(client.get(format!("{realm}/protocol/openid-connect/userinfo"))
        .bearer_auth(access))?
        .error_for_status()?
        .json()?;
    ensure!(
        field(&profile, "sub")? == field(&claims, "sub")?,
        "subject mismatch"
    );
    let offline = client_id == AGENT && tokens["scope"].as_str().is_some_and(|v| {
        v.split_ascii_whitespace().any(|scope| scope == "offline_access")
    });
    Ok(Some(json!({"access":access,"refresh":field(&tokens,"refresh_token")?,
        "clientId":client_id,"offline":offline,"provider":backend})))
}

#[cfg(windows)]
fn local_consent(account: &str) -> bool {
    use windows::{
        Win32::UI::WindowsAndMessaging::*,
        core::{PCWSTR, w},
    };
    let text:Vec<u16>=format!("将本机绑定到 {} 的账号 {account}？\n该账号将登记为本机唯一云端关联账号。仅本人操作时确认。\0", issuer()).encode_utf16().collect();
    // SAFETY: both UTF-16 inputs are NUL-terminated and live throughout this modal call.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            w!("OpenCoT · 本机确认"),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING | MB_SETFOREGROUND,
        ) == IDYES
    }
}
#[cfg(not(windows))]
fn local_consent(_: &str) -> bool {
    false
}

fn read(db: &Connection, scope: Scope, id: &str) -> Result<Option<Value>> {
    read_bound(db, scope, id, issuer())
}

fn read_bound(db: &Connection, scope: Scope, id: &str, context: &str) -> Result<Option<Value>> {
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM protected_credentials WHERE slot=?1)",
        [id],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(None);
    }
    let mut raw = credentials::read(db, scope, id, context)?;
    if raw.is_none()
        && context == AGENT_ISSUER
        && matches!(
            (scope, id),
            (Scope::Account, "cloud-session") | (Scope::Device, "cloud-owner")
        )
    {
        raw = credentials::read(db, scope, id, LEGACY_AGENT_BINDING)?;
    }
    let raw = raw.ok_or_else(|| anyhow!("locked"))?;
    Ok(Some(serde_json::from_str(&raw)?))
}

fn save(db: &Connection, scope: Scope, id: &str, value: &Value) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    credentials::store(&tx, scope, id, issuer(), &value.to_string())?;
    tx.commit()?;
    Ok(())
}
fn clear(db: &Connection) -> Result<()> {
    db.execute(
        "DELETE FROM protected_credentials WHERE scope='account' AND slot='cloud-session'",
        [],
    )?;
    Ok(())
}

fn owner_allows(owner: Option<&Value>, id: &str) -> bool {
    owner.is_none_or(|v| v["accountId"] == id)
}

fn bind_device(
    db: &Connection,
    session: &mut Value,
    id: &str,
    consent: impl FnOnce(&str) -> bool,
    register: impl FnOnce(&Ed25519KeyPair) -> Result<Value>,
) -> Result<()> {
    let realm = issuer();
    let owner = read(db, Scope::Device, "cloud-owner")?;
    ensure!(
        owner_allows(owner.as_ref(), id) && consent(id),
        "local consent required"
    );
    let seed = match owner.as_ref() {
        Some(v) => field(v, "seed")?.to_owned(),
        None => random()?,
    };
    let private = B64.decode(&seed)?;
    let pair = Ed25519KeyPair::from_seed_unchecked(&private).map_err(|_| anyhow!("key"))?;

    let device = register(&pair)?;
    session["deviceId"] = json!(field(&device, "deviceId")?);
    let tx = db.unchecked_transaction()?;
    if owner.is_none() {
        credentials::store(
            &tx,
            Scope::Device,
            "cloud-owner",
            realm,
            &json!({"accountId":id,"seed":seed}).to_string(),
        )?;
    }
    credentials::store(
        &tx,
        Scope::Account,
        "cloud-session",
        realm,
        &session.to_string(),
    )?;
    tx.commit()?;
    Ok(())
}

fn open_session(extension: &str) -> Result<(Connection, Client)> {
    let path = crate::runtime::stdio::runtime_db_path_from_env().with_extension(extension);
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(15))?;
    db.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE;
        CREATE TABLE IF NOT EXISTS protected_credentials(scope TEXT, slot TEXT PRIMARY KEY, sealed BLOB NOT NULL); COMMIT;")?;
    Ok((db, http_client()?))
}

fn http_client() -> Result<Client> {
    Ok(Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?)
}

fn revoked(code: &Value) -> bool {
    matches!(code["code"].as_str(), Some("SESSION_REVOKED" | "DEVICE_REVOKED"))
}

// Serialize refresh-token rotation with the desktop login and sign-out commands.
fn verify_session(
    db: &Connection,
    client: &Client,
    api: &str,
    session: &mut Value,
    login: bool,
) -> Result<Option<Value>> {
    verify_at(db, client, api, issuer(), session, login)
}

fn verify_at(
    db: &Connection,
    client: &Client,
    api: &str,
    realm: &str,
    session: &mut Value,
    login: bool,
) -> Result<Option<Value>> {
    verify_grant(db, client, api, realm, session, login, false)
}

fn verify_grant(
    db: &Connection,
    client: &Client,
    api: &str,
    realm: &str,
    session: &mut Value,
    login: bool,
    desktop: bool,
) -> Result<Option<Value>> {
    let mut retried = false;
    let me: Value = loop {
        let r = exchange(client.get(format!("{api}/me"))
            .bearer_auth(field(&session, "access")?))?;
        if r.status().is_success() {
            break r.json()?;
        }
        ensure!(r.status().as_u16() == 401, "offline");
        let code = r.json::<Value>()?;
        if login {
            return Err(anyhow!("login rejected"));
        }
        if matches!(code["code"].as_str(), Some("INVALID_TOKEN" | "TOKEN_EXPIRED"))
            && !desktop && !same_provider(client, realm, session)? {
            // Preserve the encrypted login for rollback. Never rotate a grant
            // at a different identity backend.
            return Ok(None);
        }
        if !retried && code["code"] == "TOKEN_EXPIRED" {
            retried = true;
            let r = exchange(client
                .post(format!("{realm}/protocol/openid-connect/token"))
                .form(&[
                    ("grant_type", "refresh_token"),
                    ("client_id", session_client(session)?),
                    ("refresh_token", field(&session, "refresh")?),
                ]))?;
            if r.status().is_success() {
                let t: Value = r.json()?;
                session["access"] = json!(field(&t, "access_token")?);
                if let Some(v) = t["refresh_token"].as_str().filter(|v| !v.is_empty()) {
                    session["refresh"] = json!(v);
                }
                // The previous refresh token may have been consumed. Persist
                // the rotation under the existing account lock before /me.
                // No token is used for a model until /me confirms the owner.
                if desktop {
                    let tx = db.unchecked_transaction()?;
                    credentials::store(&tx, Scope::Account, "cloud-session", DESKTOP_CONTEXT, &session.to_string())?;
                    tx.commit()?;
                } else {
                    save(db, Scope::Account, "cloud-session", session)?;
                }
                continue;
            }
            let invalid = r.status().as_u16() == 400
                && r.json::<Value>().is_ok_and(|v| v["error"] == "invalid_grant");
            ensure!(invalid, "refresh temporarily unavailable");
        } else {
            ensure!(revoked(&code), "verification unavailable");
        }
        // Only the desktop may remove its own login.
        if !desktop { clear(db)?; }
        return Ok(None);
    };
    let id = field(&me, "accountId")?;
    ensure!(
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "identity"
    );
    if !login {
        ensure!(session["accountId"] == id, "account mismatch")
    }
    session["accountId"] = json!(id);
    if login {
        save(db, Scope::Account, "cloud-session", session)?
    }
    Ok(Some(me))
}

// Bind one inference to an enrolled instance. Only the pinned account port
// receives these headers. Its busy retries reuse the same request builder.
pub(crate) fn usage_headers(
    account: &str,
    model: &str,
    bearer: &str,
) -> std::collections::BTreeMap<String, String> {
    let Some(home) = std::env::var_os("OPENCOT_HOME").filter(|p| !p.is_empty() && agent()) else {
        return Default::default();
    };
    let path = std::path::PathBuf::from(home).join("public-remote.json");
    let Ok(info) = std::fs::symlink_metadata(&path) else {
        return Default::default();
    };
    if !info.is_file() || info.len() > 2048 {
        return Default::default();
    }
    std::fs::File::open(path).ok()
        .and_then(|f| serde_json::from_reader(f.take(2049)).ok())
        .and_then(|cfg| usage_proof(&cfg, account, model, bearer, Uuid::new_v4()))
        .unwrap_or_default()
}

fn usage_proof(
    cfg: &Value, account: &str, model: &str, bearer: &str, call: Uuid,
) -> Option<std::collections::BTreeMap<String, String>> {
    let uid = cfg["agent"].as_str()?;
    let secret = cfg["secret"].as_str()?;
    if cfg["owner"].as_str()? != account || uid.len() != 26
        || !uid.bytes().all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
        || !b"aeimquy4".contains(&uid.as_bytes()[25])
        || secret.len() != 64 || !secret.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return None;
    }
    let token_hash = hex::encode(Sha256::digest(bearer.as_bytes()));
    let data = format!("opencot-usage-v1\n{account}\n{uid}\n{call}\n{token_hash}\n{model}");
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
    let proof = ring::hmac::sign(&key, data.as_bytes());
    Some(std::collections::BTreeMap::from([
        ("X-OpenCoT-Remote-Uid".to_owned(), uid.to_owned()),
        ("X-OpenCoT-Call-Id".to_owned(), call.to_string()),
        ("X-OpenCoT-Usage-Proof".to_owned(), hex::encode(proof.as_ref())),
    ]))
}

#[test]
fn usage_proof_is_bound_to_the_enrolled_account_model_and_call() {
    let mut cfg = json!({"owner":"owner","agent":"a".repeat(26),"secret":"b".repeat(64)});
    let call = Uuid::new_v4();
    let headers = usage_proof(&cfg,"owner","model","test-token",call).unwrap();
    assert_eq!(headers.len(), 3);
    assert_eq!(headers, usage_proof(&cfg,"owner","model","test-token",call).unwrap());
    for (model, token, id) in [("other","test-token",call),("model","test-token",Uuid::new_v4()),("model","new-token",call)] {
        let other = usage_proof(&cfg,"owner",model,token,id).unwrap();
        assert_ne!(headers["X-OpenCoT-Usage-Proof"],other["X-OpenCoT-Usage-Proof"]);
    }
    assert!(usage_proof(&cfg,"other","model","test-token",call).is_none());
    cfg["agent"] = json!("bad");
    assert!(usage_proof(&cfg,"owner","model","test-token",call).is_none());
}

fn desktop_pin() -> Result<Option<String>> {
    let Some(pin) = std::env::var_os("OPENCOT_AGENT_DESKTOP_ACCOUNT") else {
        return Ok(None);
    };
    ensure!(cfg!(windows) && std::env::var("OPENCOT_CLOUD_LOGIN").as_deref() == Ok("agent"),
        "desktop account requires an interactive Windows profile");
    let pin = pin.into_string().map_err(|_| anyhow!("invalid account"))?;
    ensure!(pin == "@discover" || (!pin.is_empty() && pin.len() <= 128 &&
        pin.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))), "invalid account");
    Ok(Some(pin))
}

fn desktop_realm(session: &Value) -> Result<&'static str> {
    ensure!(session_client(session)? == DESKTOP, "unexpected desktop client");
    match session.get("issuer") {
        None => Ok(DESKTOP_CONTEXT),
        Some(v) if v == AGENT_ISSUER => Ok(AGENT_ISSUER),
        Some(v) if v == LEGACY_AGENT_BINDING => Ok(LEGACY_AGENT_BINDING),
        _ => Err(anyhow!("unexpected desktop issuer")),
    }
}

// Shared only on explicit opt-in. No path from a workspace, model, URL or RPC.
// Use the same exclusive transaction discipline as desktop refresh and logout.
fn desktop_grant(pin: &str) -> Result<Option<(String, String, Client)>> {
    let root = std::path::PathBuf::from(std::env::var_os("APPDATA").ok_or_else(|| anyhow!("profile"))?);
    ensure!(root.is_absolute(), "profile");
    let path = root.join("@opencot").join("opencot.cloud-dev.sqlite");
    if !path.try_exists()? { return Ok(None); }
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE |
        rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.busy_timeout(Duration::from_secs(15))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;")?;
    let Some(mut session) = read_bound(&db, Scope::Account, "cloud-session", DESKTOP_CONTEXT)? else {
        return Ok(None);
    };
    let account = field(&session, "accountId")?.to_owned();
    ensure!(pin == "@discover" || pin == account, "desktop account mismatch");
    let realm = desktop_realm(&session)?;
    let client = http_client()?;
    if verify_grant(&db, &client, "https://dev.opencot.ai/api/v1", realm, &mut session, false, true)?.is_none() {
        return Ok(None);
    }
    Ok(Some((account, field(&session, "access")?.to_owned(), client)))
}

fn desktop_command(args: &[String], pin: &str) -> Result<Value> {
    match args.first().map(String::as_str) {
        Some("status") if args.len() == 1 => {
            let Some((account, token, client)) = desktop_grant(pin)? else {
                return Ok(json!({"signedIn":false}));
            };
            let data = wallet_get(&client, &token, "models").ok_or_else(|| anyhow!("models unavailable"))?;
            let balance = wallet_get(&client, &token, "balance").and_then(|v| balance_summary(&v));
            Ok(json!({"signedIn":true,"desktop":true,"accountId":account,"accountModels":model_ids(&data),
                "accountInputs":model_inputs(&data),"accountBalance":balance}))
        }
        Some("wallet") if pin != "@discover" && args.get(1).map(String::as_str) == Some("account")
            && args.get(2).map(String::as_str) == Some(pin) && args.len() <= 4 => {
                let mut result = agent_wallet(args)?;
                result["desktop"] = json!(true);
                Ok(result)
            }
        _ => Err(anyhow!("unsupported desktop account command")),
    }
}

// Not exposed as a --cloud action or an IPC method. Never return tokens in a
// serialized response; the runtime requests one only for a pinned account port.
pub(crate) fn model_access(account: &str) -> Result<String> {
    ensure!(dev(), "disabled");
    if let Some(pin) = desktop_pin()? {
        ensure!(pin != "@discover" && pin == account, "desktop account mismatch");
        let (_, token, _) = desktop_grant(&pin)?.ok_or_else(|| anyhow!("signed out"))?;
        return Ok(token);
    }
    let (db, client) = open_session(cloud_store())?;
    let mut session =
        read(&db, Scope::Account, "cloud-session")?.ok_or_else(|| anyhow!("signed out"))?;
    ensure!(field(&session, "accountId")? == account, "account mismatch");
    ensure!(
        verify_session(
            &db,
            &client,
            "https://dev.opencot.ai/api/v1",
            &mut session,
            false
        )?
        .is_some(),
        "signed out"
    );
    Ok(field(&session, "access")?.to_owned())
}

fn wallet_get(client: &Client, access: &str, path: &str) -> Option<Value> {
    let r = client
        .get(format!("https://dev.opencot.ai/v1/{path}"))
        .bearer_auth(access)
        .timeout(Duration::from_secs(6))
        .send()
        .ok()?;
    if !r.status().is_success() {
        return None;
    }
    serde_json::from_reader(r.take(128 * 1024)).ok()
}

// The gateway commits the debit before emitting its response. Match its
// immutable event ID, not local turn IDs, wall-clock windows or wallet deltas.
fn match_debit(
    page: &Value, account: &str, model: &str, response: &str,
    usage: opencot_agent_core::agent::types::LlmUsage,
) -> Option<Value> {
    if !valid_cursor(response) || page["currency"] != "USD" || usage.cache_read > usage.input {
        return None;
    }
    let mut rows = page["items"].as_array()?.iter().filter(|r| r["id"] == response);
    let row = rows.next()?;
    if rows.next().is_some() || row["model"] != model ||
        row["prompt"].as_u64()? != usage.input || row["completion"].as_u64()? != usage.output ||
        row["cached"].as_u64()? != usage.cache_read {
        return None;
    }
    let charge = row["charge"].as_str()?;
    let (whole, fraction) = charge.split_once('.')?;
    if whole.is_empty() || whole.len() > 10 || (whole.len() > 1 && whole.starts_with('0'))
        || fraction.len() != 8 || !whole.bytes().chain(fraction.bytes()).all(|v| v.is_ascii_digit()) {
        return None;
    }
    Some(json!({"version":1,"currency":"USD","charge":charge,
        "eventHash":debit_key(account, response),"model":model}))
}

fn debit_key(account: &str, response: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"opencot/debit/v1\0");
    digest.update(account.as_bytes());
    digest.update([0]);
    digest.update(response.as_bytes());
    hex::encode(digest.finalize())
}

fn pending_debit(account: &str, model: &str, response: &str) -> Value {
    // This is only a lookup key. No amount or payment status can be inferred
    // until the wallet independently confirms model, usage and event identity.
    json!({"version":1,"currency":"USD","eventHash":debit_key(account,response),
        "model":model,"pending":true})
}

pub(crate) fn account_debit(
    bearer: &str, account: &str, model: &str, response: &str,
    usage: opencot_agent_core::agent::types::LlmUsage,
) -> Option<Value> {
    if !valid_cursor(response) { return None; }
    // Preserve the account-scoped identity even after a network timeout. The
    // owner can reconcile it on a later read without another inference.
    let pending = || Some(pending_debit(account, model, response));
    let Ok(client) = http_client() else { return pending() };
    for attempt in 0..2 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(250));
        }
        let mut path = String::from("usage");
        for _ in 0..3 {
            let Some(page) = wallet_get(&client, bearer, &path) else { break };
            let Some(items) = page["items"].as_array() else { break };
            if items.iter().any(|r| r["id"] == response) {
                return match_debit(&page, account, model, response, usage).or_else(pending);
            }
            let Some(cursor) = page["next"].as_str().filter(|v| valid_cursor(v)) else { break };
            path = format!("usage?before={cursor}");
        }
    }
    pending()
}

fn model_inputs(list: &Value) -> Value {
    let mut map = serde_json::Map::new();
    if let Some(rows) = list["data"].as_array() {
        for row in rows.iter().take(256) {
            if let (Some(id), Some(kinds)) = (row["id"].as_str(), row["input_modalities"].as_array()) {
                let safe = kinds.iter().filter_map(Value::as_str).filter(|s|
                    matches!(*s, "text" | "image" | "document" | "video" | "audio")
                ).take(5).collect::<Vec<_>>();
                if id.len() <= 128 { map.insert(id.into(), json!(safe)); }
            }
        }
    }
    Value::Object(map)
}

fn model_ids(v: &Value) -> Option<Vec<String>> {
    let mut ids = Vec::new();
    for item in v["data"].as_array()?.iter().take(256) {
        if let Some(id) = item["id"].as_str().filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:/".contains(&b))
        }) {
            ids.push(id.to_owned());
        }
    }
    ids.sort();
    ids.dedup();
    Some(ids)
}
fn balance_summary(v: &Value) -> Option<Value> {
    let amount = v["balance"].as_str()?;
    if v["currency"] != "USD"
        || amount.len() > 32
        || amount.is_empty()
        || !amount.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        || amount.parse::<f64>().is_err()
    {
        return None;
    }
    let mut summary = json!({"currency":"USD","balance":amount});
    let plan = &v["plan"];
    if plan["id"] == "starter-100" && plan["amount"] == "100.00000000" {
        summary["plan"] = json!({"id":"starter-100","name":"体验套餐","amount":"100.00000000"});
    }
    Some(summary)
}

// Fixed-origin wallet reader. Neither registered keys nor account bearer
// tokens are serialized into CLI, browser or worker responses.
fn agent_wallet(args: &[String]) -> Result<Value> {
    let source = args.get(1).ok_or_else(|| anyhow!("source"))?;
    let slot = args.get(2).ok_or_else(|| anyhow!("slot"))?;
    let secret = match source.as_str() {
        "account" => model_access(slot)?,
        "token" => {
            let key = if slot == "-" {
                let mut input = String::new();
                std::io::stdin().take(16385).read_to_string(&mut input)?;
                input
            } else {
                ensure!(slot.starts_with("agent-") && slot.len() <= 96, "slot");
                let db = Connection::open_with_flags(
                    crate::runtime::stdio::runtime_db_path_from_env(),
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )?;
                db.execute_batch("PRAGMA trusted_schema=OFF;")?;
                let provider = crate::storage::providers::get_provider(&db, slot)?
                    .ok_or_else(|| anyhow!("provider"))?;
                ensure!(
                    provider.vendor_key == "opencot-agent"
                        && provider.base_url.as_deref() == Some("https://dev.opencot.ai/v1")
                        && provider.enabled,
                    "wrong endpoint"
                );
                credentials::read(
                    &db,
                    Scope::Model,
                    slot,
                    &credentials::model_context(&provider),
                )?
                .ok_or_else(|| anyhow!("credential unavailable"))?
            };
            ensure!(
                key.starts_with("oct_")
                    && key.len() > 4
                    && key.len() <= 16384
                    && key.bytes().all(|c| c.is_ascii_graphic()),
                "token"
            );
            key
        }
        _ => return Err(anyhow!("unknown source")),
    };
    let mut path = "usage".to_string();
    if let Some(cursor) = args.get(3) {
        ensure!(valid_cursor(cursor), "invalid cursor");
        path.push_str("?before=");
        path.push_str(cursor);
    }
    let client = http_client()?;
    std::thread::scope(|scope| {
        let models =
            scope.spawn(|| wallet_get(&client, &secret, "models"));
        let usage =
            scope.spawn(|| wallet_get(&client, &secret, &path).and_then(|v|
                usage_summary(&v, (source == "account").then_some(slot.as_str()))));
        let balance = wallet_get(&client, &secret, "balance").and_then(|v| balance_summary(&v));
        let catalog = models.join().ok().flatten();
        let models = catalog.as_ref().and_then(model_ids);
        let inputs = catalog.as_ref().map(model_inputs);
        let usage = usage.join().ok().flatten();
        ensure!(
            balance.is_some() || models.is_some() || usage.is_some(),
            "wallet unavailable"
        );
        Ok(json!({"models":models,"inputs":inputs,"balance":balance,"usage":usage}))
    })
}

fn valid_cursor(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 160
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_:.-".contains(&c))
}

fn usage_summary(v: &Value, account: Option<&str>) -> Option<Value> {
    let money = |value: &Value| {
        balance_summary(&json!({"balance":value,"currency":"USD"})).map(|b| b["balance"].clone())
    };
    let mut summary = balance_summary(v)?;
    summary["spent"] = money(&v["spent"])?;
    let timestamp = |value: &Value| {
        value
            .as_str()
            .filter(|s| {
                s.len() <= 40
                    && s.bytes()
                        .all(|c| c.is_ascii_digit() || b"T:Z+.-".contains(&c))
            })
            .map(|s| s.to_string())
    };
    summary["expires"] = json!(timestamp(&v["expires"]));
    summary["next"] = json!(v["next"].as_str().filter(|s| valid_cursor(s)));
    let mut items = Vec::new();
    for row in v["items"].as_array()?.iter().take(20) {
        let model = row["model"].as_str()?;
        if model.len() > 128
            || !model
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.:/".contains(&c))
        {
            continue;
        }
        let mut item = json!({
            "created": timestamp(&row["created"]), "model":model,
            "prompt":row["prompt"].as_u64()?, "completion":row["completion"].as_u64()?,
            "cached":row["cached"].as_u64()?, "charge":money(&row["charge"])?,
        });
        if let (Some(account), Some(id)) = (account, row["id"].as_str().filter(|v| valid_cursor(v))) {
            item["eventHash"] = json!(debit_key(account, id));
        }
        items.push(item);
    }
    summary["items"] = json!(items);
    Some(summary)
}

fn login_ticket(db: &Connection, ticket: Option<&str>) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS agent_login(id INTEGER PRIMARY KEY, ticket TEXT)",
    )?;
    db.execute("INSERT OR REPLACE INTO agent_login VALUES (1,?1)", [ticket])?;
    Ok(())
}

fn consume_ticket(db: &Connection, ticket: &str) -> Result<bool> {
    Ok(db.execute("DELETE FROM agent_login WHERE id=1 AND ticket=?1", [ticket])? == 1)
}

fn run(args: &[String]) -> Result<Value> {
    ensure!(
        std::env::var("OPENCOT_CLOUD_LOGIN").as_deref() == Ok("1") || dev(),
        "disabled"
    );
    if let Some(pin) = desktop_pin()? {
        return desktop_command(args, &pin);
    }
    let action = args.first().ok_or_else(|| anyhow!("command"))?.as_str();
    let realm = issuer();
    let (api, extension) = if dev() {
        ("https://dev.opencot.ai/api/v1", cloud_store())
    } else {
        ("http://127.0.0.1:18081/api/v1", "cloud-lab.sqlite")
    };
    if agent() && action == "wallet" {
        return agent_wallet(args);
    }
    // A concurrent logout or more recent login invalidates any pending
    // callback, even when the two commands came from different processes.
    let authorized = if action == "login" {
        let (db, client) = open_session(extension)?;
        let ticket = random()?;
        login_ticket(&db, Some(&ticket))?;
        drop(db);
        Some((ticket, authorize(&client)?))
    } else {
        None
    };
    let (db, client) = open_session(extension)?;
    if action == "logout" {
        login_ticket(&db, None)?;
    }
    let mut session = match action {
        "login" => {
            let (ticket, session) = authorized.ok_or_else(|| anyhow!("login"))?;
            ensure!(consume_ticket(&db, &ticket)?, "superseded login");
            let Some(session) = session else { return Ok(json!({"signedIn":false,"cancelled":true})); };
            session
        }
        "status" | "logout" | "bind" | "revoke" | "drive" | "connect" => {
            match read(&db, Scope::Account, "cloud-session")? {
                Some(v) => v,
                None => return Ok(json!({"signedIn":false})),
            }
        }
        _ => return Err(anyhow!("command")),
    };
    if action == "logout" {
        clear(&db)?;
        if !same_provider(&client, realm, &session).unwrap_or(false) {
            return Ok(json!({"signedIn":false,"pending":true}));
        }
        let ok = client
            .post(format!("{api}/auth/logout"))
            .bearer_auth(field(&session, "access")?)
            .send()
            .is_ok_and(|r| r.status().is_success());
        let client_id = session_client(&session)?;
        let refresh = field(&session, "refresh")?;
        let oidc = if client_id == AGENT {
            client.post(format!("{realm}/protocol/openid-connect/revoke"))
                .form(&[("client_id", client_id), ("token", refresh),
                    ("token_type_hint", "refresh_token")])
        } else {
            client.post(format!("{realm}/protocol/openid-connect/logout"))
                .form(&[("client_id", client_id), ("refresh_token", refresh)])
        }.send().is_ok_and(|r| r.status().is_success());
        return Ok(json!({"signedIn":false,"pending":!(ok&&oidc)}));
    }
    let Some(me) = verify_session(&db, &client, api, &mut session, action == "login")? else {
        return Ok(json!({"signedIn":false,"expired":true}));
    };
    let id = field(&me, "accountId")?;
    let owner = read(&db, Scope::Device, "cloud-owner")?;
    let allowed = owner_allows(owner.as_ref(), id);
    let access = field(&session, "access")?.to_owned();
    if action == "connect" || action == "drive" {
        ensure!(dev(), "disabled");
        drop(db);
        return if action == "connect" {
            ensure!(
                args.get(1).map(String::as_str) == Some(id),
                "account mismatch"
            );
            super::connect::request(&client, &access, args)
        } else {
            drive::request(&client, &access, id)
        };
    }
    let send = |req: reqwest::blocking::RequestBuilder| -> Result<reqwest::blocking::Response> {
        let response = req.bearer_auth(&access).send()?;
        if response.status().as_u16() == 401 {
            if response.json::<Value>().is_ok_and(|v| revoked(&v)) {
                clear(&db)?;
            }
            return Err(anyhow!("account verification unavailable"));
        }
        Ok(response.error_for_status()?)
    };
    if action == "bind" {
        bind_device(&db, &mut session, id, local_consent, |pair| {
            let challenge: Value = send(client.post(format!("{api}/devices/challenges")).json(
            &json!({
                "deviceName":if agent() {"OpenCoT Agent"} else {"OpenCoT Desktop"},"publicKey":B64.encode(pair.public_key().as_ref())
            }),
        ))?
        .json()?;
            let cid = field(&challenge, "challengeId")?;
            let payload = format!("opencot-device-v1\n{cid}\n{}", field(&challenge, "nonce")?);
            let device:Value=send(client.post(format!("{api}/devices/bind"))
            .header("Idempotency-Key",Uuid::new_v4().to_string())
            .json(&json!({"challengeId":cid,"proof":B64.encode(pair.sign(payload.as_bytes()).as_ref())})))?.json()?;
            Ok(device)
        })?;
    }
    if action == "revoke" {
        let target = args.get(1).ok_or_else(|| anyhow!("target"))?;
        ensure!(
            !target.is_empty()
                && target.len() <= 128
                && target
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "device"
        );
        send(client.post(format!("{api}/devices/{target}/revoke")))?;
        if session["deviceId"] == *target {
            clear(&db)?;
            return Ok(json!({"signedIn":false,"expired":true}));
        }
    }
    let list: Value = send(client.get(format!("{api}/devices")))?.json()?;
    let devices: Vec<Value> = list["devices"]
        .as_array()
        .ok_or_else(|| anyhow!("devices"))?
        .iter()
        .map(
            |v| json!({"deviceId":v["deviceId"],"deviceName":v["deviceName"],"status":v["status"]}),
        )
        .collect();
    drop(db);
    let (catalog, balance) = if dev() {
        std::thread::scope(|scope| {
            let models =
                scope.spawn(|| wallet_get(&client, &access, "models"));
            let balance = wallet_get(&client, &access, "balance").and_then(|v| balance_summary(&v));
            (models.join().ok().flatten(), balance)
        })
    } else {
        (None, None)
    };
    let models = catalog.as_ref().and_then(model_ids);
    let inputs = catalog.as_ref().map(model_inputs);
    // Drive failures must not prevent local sign-out or device management.
    let drive = if !agent() && dev() && matches!(action, "login" | "status") {
        client
            .get("https://dev.opencot.ai/api/desktop/drive")
            .bearer_auth(&access)
            .timeout(Duration::from_secs(5))
            .send()
            .and_then(|r| r.error_for_status())
            .ok()
            .and_then(|r| serde_json::from_reader::<_, Value>(r.take(16384)).ok())
            .and_then(|v| drive_summary(&v))
    } else {
        None
    };
    Ok(
        json!({"signedIn":true,"provider":session["provider"],"offline":session["offline"] == true,"accountId":id,"displayName":me["displayName"],"current":session["deviceId"],"canBind":allowed,"devices":devices,"drive":drive,"accountModels":models,"accountInputs":inputs,"accountBalance":balance}),
    )
}

fn drive_summary(v: &Value) -> Option<Value> {
    let used = v["used"].as_u64()?;
    let limit = v["limit"].as_u64()?;
    if limit == 0 || used > limit {
        return None;
    }
    let mut files = vec![];
    for file in v["recent"].as_array()?.iter().take(3) {
        files.push(json!({"name":file["name"].as_str()?, "size":file["size"].as_u64()?}));
    }
    Some(json!({"used":used, "limit":limit, "count":v["count"].as_u64()?, "recent":files}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_billing_does_not_manage_desktop_identity() {
        for action in ["logout", "bind", "revoke", "login", "connect", "register"] {
            assert!(desktop_command(&[action.to_owned()], "account").is_err());
        }
        let wallet = ["wallet", "account", "alice"].map(String::from);
        assert!(desktop_command(&wallet, "@discover").is_err());
        assert!(desktop_command(&wallet, "bob").is_err());
        assert!(desktop_realm(&json!({"issuer":AGENT_ISSUER,"clientId":AGENT})).is_err());
        assert!(desktop_realm(&json!({"issuer":"https://example.invalid"})).is_err());
        assert_eq!(desktop_realm(&json!({"issuer":AGENT_ISSUER})).unwrap(), AGENT_ISSUER);
        assert_eq!(desktop_realm(&json!({})).unwrap(), DESKTOP_CONTEXT);
    }

    #[test]
    fn account_receipt_is_exact_scoped_and_unambiguous() {
        let usage = opencot_agent_core::agent::types::LlmUsage {
            input: 42, output: 9, cache_read: 12, ..Default::default()
        };
        let row = json!({"id":"original","model":"luna","prompt":42,"cached":12,
            "completion":9,"charge":"0.00000001","extra":"private"});
        let page = json!({"currency":"USD","items":[row]});
        let check = |p: &Value| match_debit(p,"acct","luna","original",usage);
        let receipt = check(&page).unwrap();
        let pending = pending_debit("acct", "luna", "original");
        assert_eq!(pending["eventHash"], receipt["eventHash"]);
        assert!(pending.get("charge").is_none());
        let wallet = json!({"currency":"USD","balance":"1.0","spent":"0.1","items":[row]});
        let item = &usage_summary(&wallet, Some("acct")).unwrap()["items"][0];
        assert_eq!(item["eventHash"], pending["eventHash"]);
        assert!(item.get("id").is_none());
        assert!(usage_summary(&wallet, None).unwrap()["items"][0].get("eventHash").is_none());
        assert_eq!(receipt["charge"],"0.00000001");
        assert_eq!(receipt["eventHash"].as_str().unwrap().len(),64);
        assert!(!receipt.to_string().contains("original"));
        assert!(!receipt.to_string().contains("private"));
        assert_ne!(receipt,match_debit(&page,"other","luna","original",usage).unwrap());
        assert!(check(&json!({"currency":"USD","items":[row,row]})).is_none());
        assert!(check(&json!({"currency":"EUR","items":[row]})).is_none());
        for (k,v) in [("id",json!("other")),("model",json!("sol")),("cached",json!(1)),
            ("completion",json!(1)),("prompt",json!(1)),("charge",json!("-1.00000000")),
            ("charge",json!("1e-08")),("charge",json!(0))] {
            let mut wrong = page.clone();
            wrong["items"][0][k] = v;
            assert!(check(&wrong).is_none(), "{k}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn old_agent_slots_survive_the_issuer_change_without_widening_desktop_access() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE protected_credentials(scope TEXT,slot TEXT PRIMARY KEY,sealed BLOB NOT NULL)")?;
        for (scope, id) in [(Scope::Account, "cloud-session"), (Scope::Device, "cloud-owner")] {
            let tx = db.transaction()?;
            credentials::store(&tx, scope, id, LEGACY_AGENT_BINDING, r#"{"accountId":"A"}"#)?;
            tx.commit()?;
            assert_eq!(read_bound(&db, scope, id, AGENT_ISSUER)?.unwrap()["accountId"], "A");
            assert!(read_bound(&db, scope, id, "https://dev.opencot.ai/realms/opencot-dev").is_err());
            let tx = db.transaction()?;
            credentials::store(&tx, scope, id, AGENT_ISSUER, r#"{"accountId":"B"}"#)?;
            tx.commit()?;
            assert_eq!(read_bound(&db, scope, id, AGENT_ISSUER)?.unwrap()["accountId"], "B");
        }
        Ok(())
    }

    #[test]
    fn stale_or_consumed_login_is_discarded() {
        let db = Connection::open_in_memory().unwrap();
        login_ticket(&db, Some("first")).unwrap();
        login_ticket(&db, Some("second")).unwrap();
        assert!(!consume_ticket(&db, "first").unwrap());
        assert!(consume_ticket(&db, "second").unwrap());
        assert!(!consume_ticket(&db, "second").unwrap());
        login_ticket(&db, Some("third")).unwrap();
        login_ticket(&db, None).unwrap();
        assert!(!consume_ticket(&db, "third").unwrap());
    }

    #[test]
    fn pinned_identity_contract() {
        let base = format!("{AGENT_ISSUER}/protocol/openid-connect");
        let mut d = json!({"issuer":AGENT_ISSUER,"authorization_endpoint":format!("{base}/auth"),
            "token_endpoint":format!("{base}/token"),"jwks_uri":format!("{base}/certs"),
            "userinfo_endpoint":format!("{base}/userinfo")});
        assert_eq!(contract(AGENT_ISSUER,&d).unwrap(),"legacy");
        d["opencot_provider"]=json!("casdoor");
        assert_eq!(contract(AGENT_ISSUER,&d).unwrap(),"casdoor");
        d["token_endpoint"]=json!("https://other.invalid/token");
        assert!(contract(AGENT_ISSUER,&d).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn expiry_rotates_once_and_revoke_clears_without_refresh() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE protected_credentials(scope TEXT,slot TEXT PRIMARY KEY,sealed BLOB NOT NULL)")?;
        let socket = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", socket.local_addr()?);
        let server = std::thread::spawn(move || {
            for (method, status, body) in [
                ("GET /me", 401, json!({"code":"TOKEN_EXPIRED"})),
                (
                    "POST /protocol/openid-connect/token",
                    200,
                    json!({"access_token":"fresh","refresh_token":"rotated"}),
                ),
                ("GET /me", 503, json!({"code":"IDENTITY_UNAVAILABLE"})),
                ("GET /me", 200, json!({"accountId":"A"})),
                ("GET /me", 401, json!({"code":"DEVICE_REVOKED"})),
            ] {
                let (mut stream, _) = socket.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut headers = String::new();
                loop {
                    assert!(reader.read_line(&mut headers).unwrap() > 0);
                    if headers.ends_with("\r\n\r\n") {
                        break;
                    }
                }
                assert!(headers.starts_with(method));
                if method.starts_with("POST") {
                    let len = headers
                        .lines()
                        .find_map(|s| s.strip_prefix("content-length: "))
                        .unwrap();
                    let mut form = vec![0u8; len.parse().unwrap()];
                    reader.read_exact(&mut form).unwrap();
                    assert!(
                        String::from_utf8(form)
                            .unwrap()
                            .contains("refresh_token=old")
                    );
                }
                let text = body.to_string();
                write!(stream,"HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",text.len()).unwrap();
            }
        });
        let client = http_client()?;
        let mut session = json!({"access":"expired","refresh":"old","accountId":"A"});
        assert!(verify_at(&db, &client, &url, &url, &mut session, false).is_err());
        let saved = read(&db, Scope::Account, "cloud-session")?.unwrap();
        assert_eq!(saved["refresh"], "rotated");
        assert_eq!(saved["access"], "fresh");
        session = saved;
        assert!(verify_at(&db, &client, &url, &url, &mut session, false)?.is_some());
        assert!(verify_at(&db, &client, &url, &url, &mut session, false)?.is_none());
        assert!(read(&db, Scope::Account, "cloud-session")?.is_none());
        server.join().unwrap();
        Ok(())
    }

    #[test]
    fn wallet_is_projected_to_non_secret_fields() {
        assert_eq!(model_inputs(&json!({"data":[{"id":"future","input_modalities":["audio","video","secret",1]}]})),json!({"future":["audio","video"]}));
        assert_eq!(model_ids(&json!({"data":[{"id":"gpt-6-luna","token":"x"},{"id":"gpt-6-luna"},{"id":"bad model"}]})).unwrap(),vec!["gpt-6-luna"]);
        assert_eq!(
            balance_summary(&json!({"balance":"0.00100000","currency":"USD","access":"x"})),
            Some(json!({"balance":"0.00100000","currency":"USD"}))
        );
        assert!(balance_summary(&json!({"balance":"nan","currency":"USD"})).is_none());
    }

    #[test]
    fn usage_excludes_credentials_and_freeform_fields() {
        let mut page = json!({"balance":"1.20000000","spent":"0.01","currency":"USD","next":"id-1",
            "apiKey":"SECRET","items":[{"model":"m","prompt":5,"cached":0,"completion":4,
            "charge":"0.01","reply":"SECRET","rates":{"key":"SECRET"}}]});
        let safe = usage_summary(&page, None).unwrap();
        assert_eq!(safe["balance"], "1.20000000");
        assert_eq!(safe["items"][0]["prompt"], 5);
        assert!(!safe.to_string().contains("SECRET"));
        page["items"][0]["prompt"] = json!("SECRET");
        assert!(usage_summary(&page, None).is_none());
        assert!(!valid_cursor("id&other=1"));
    }

    #[test]
    fn drive_limits_and_fields() {
        let mut v =
            json!({"used":4,"limit":10,"count":1,"recent":[{"name":"a","size":4,"id":"private"}]});
        assert!(drive_summary(&v).unwrap()["recent"][0].get("id").is_none());
        v["limit"] = json!(1);
        assert!(drive_summary(&v).is_none());
    }

    #[test]
    fn isolated_agent_client_and_loopback_return() {
        assert_eq!(session_client(&json!({})).unwrap(), DESKTOP);
        assert_eq!(session_client(&json!({"clientId":AGENT})).unwrap(), AGENT);
        assert!(session_client(&json!({"clientId":"oct-web"})).is_err());
        for site in ["https://dev.opencot.ai", "https://opencot.ai"] {
            let url = login_portal(site, "state=a").unwrap();
            assert_eq!(url.path(), "/agent/authorize");
            assert_eq!(url.fragment(), Some("state=a"));
            assert!(url.query().is_none());
        }
        assert!(login_portal("https://opencot.ai@invalid.example", "state=a").is_err());
        assert!(callback_response(Some(51001)).contains("Location: http://127.0.0.1:51001/#account-return\r\n"));
        assert!(!callback_response(None).contains("Location:"));
        assert!(!callback_response(Some(80)).contains("Location:"));
    }

    #[test]
    fn callback_bound_to_issuer_path_and_state() {
        let realm = issuer();
        let req = format!("GET /callback?iss={realm}&state=expected&code=test HTTP/1.1");
        assert_eq!(parse_callback(&req, "expected").unwrap(), LoginResult::Code("test".into()));
        assert_eq!(parse_callback(&req.replace("code=test", "error=access_denied"), "expected").unwrap(), LoginResult::Denied);
        assert_eq!(parse_callback(&req.replace("code=test", "error=server_error"), "expected").unwrap(), LoginResult::Failed);
        for invalid in [
            req.replace("expected", "other"),
            req.replace("callback", "wrong"),
            req.replace(issuer(), "https://example.invalid"),
            req.replace("code=test", "code=x&error=access_denied"),
            req.replace("code=test", "code=x&code=test"),
        ] {
            assert!(parse_callback(&invalid, "expected").is_err());
        }
    }
    #[cfg(windows)]
    #[test]
    fn binding_requires_local_consent_and_remote_success() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE protected_credentials(scope TEXT,slot TEXT PRIMARY KEY,sealed BLOB NOT NULL)").unwrap();
        let mut session = json!({"accountId":"A"});
        assert!(
            bind_device(
                &db,
                &mut session,
                "A",
                |_| false,
                |_| panic!("no network after refusal")
            )
            .is_err()
        );
        assert!(
            bind_device(
                &db,
                &mut session,
                "A",
                |_| true,
                |_| Err(anyhow!("offline"))
            )
            .is_err()
        );
        assert!(read(&db, Scope::Device, "cloud-owner").unwrap().is_none());
        bind_device(
            &db,
            &mut session,
            "A",
            |_| true,
            |_| Ok(json!({"deviceId":"dev1"})),
        )
        .unwrap();
        assert_eq!(session["deviceId"], "dev1");
        assert!(
            bind_device(
                &db,
                &mut json!({"accountId":"B"}),
                "B",
                |_| panic!("no consent for other actor"),
                |_| panic!()
            )
            .is_err()
        );
        assert_eq!(
            read(&db, Scope::Device, "cloud-owner").unwrap().unwrap()["accountId"],
            "A"
        );
    }

    #[cfg(windows)]
    #[test]
    fn owner_survives_logout_and_restart() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("test.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE protected_credentials(scope TEXT,slot TEXT PRIMARY KEY,sealed BLOB NOT NULL)").unwrap();
        save(
            &db,
            Scope::Device,
            "cloud-owner",
            &json!({"accountId":"A","seed":random().unwrap()}),
        )
        .unwrap();
        save(
            &db,
            Scope::Account,
            "cloud-session",
            &json!({"access":"test-session"}),
        )
        .unwrap();
        clear(&db).unwrap();
        drop(db);
        let db = Connection::open(path).unwrap();
        let owner = read(&db, Scope::Device, "cloud-owner").unwrap();
        assert!(owner_allows(owner.as_ref(), "A"));
        assert!(!owner_allows(owner.as_ref(), "B"));
        assert!(
            read(&db, Scope::Account, "cloud-session")
                .unwrap()
                .is_none()
        );
    }
}
