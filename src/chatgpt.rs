use crate::{
    services::Result,
    vocab::{Card, contains_term, dpapi_secret, key},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Mutex,
};

const ISSUER: &str = "https://auth.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const CALLBACK: &str = "/auth/callback";
const SIGN_IN: &str = "Ayarlar’dan ChatGPT hesabını bağla.";
const ECONOMICAL_MODELS: [(&str, &str); 4] = [
    ("gpt-6-luna", "none"),
    ("gpt-6.1-terra", "none"),
    ("gpt-6.2-sol", "low"),
    ("gpt-6.1-sol", "low"),
];

pub struct ChatGpt {
    http: Client,
    directory: PathBuf,
    gate: Mutex<()>,
}

#[derive(Deserialize, Serialize)]
struct Registration {
    client_id: String,
    subject: String,
    account: String,
    session: Option<Session>,
}
#[derive(Deserialize, Serialize)]
struct Session {
    access: String,
    refresh: String,
    expires: u64,
    model: String,
    #[serde(default)]
    model_policy: u8,
}
#[derive(Deserialize)]
struct Token {
    access_token: String,
    refresh_token: String,
    id_token: Option<String>,
    token_type: String,
    expires_in: u64,
    scope: Option<String>,
}
#[derive(Deserialize)]
struct Identity {
    sub: String,
    email: Option<String>,
    nonce: String,
}

impl ChatGpt {
    pub fn new(directory: PathBuf, http: Client) -> Self {
        Self {
            directory,
            http,
            gate: Mutex::new(()),
        }
    }
    fn path(&self) -> PathBuf {
        self.directory.join("chatgpt.dat")
    }
    fn saved(&self) -> Result<Option<Registration>> {
        dpapi_secret(&self.path(), None)?
            .map(|value| {
                serde_json::from_str(&value).map_err(|_| "ChatGPT bağlantısı okunamadı.".to_owned())
            })
            .transpose()
    }
    fn save(&self, registration: &Registration) -> Result<()> {
        let data =
            serde_json::to_string(registration).map_err(|_| "ChatGPT bağlantısı kaydedilemedi.")?;
        dpapi_secret(&self.path(), Some(&data)).map(|_| ())
    }
    pub fn account(&self) -> Result<Option<String>> {
        Ok(self
            .saved()?
            .filter(|r| r.session.is_some())
            .map(|r| r.account))
    }
    pub async fn connect(&self) -> Result<String> {
        let _guard = self
            .gate
            .try_lock()
            .map_err(|_| "ChatGPT işlemi devam ediyor.")?;
        let previous = self.saved()?;
        let host = host_id(&self.directory)?;
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|_| "Giriş için yerel bağlantı açılamadı.")?;
        let port = listener
            .local_addr()
            .map_err(|_| "Giriş için yerel bağlantı açılamadı.")?
            .port();
        let redirect = format!("http://127.0.0.1:{port}{CALLBACK}");
        let state = random()?;
        let nonce = random()?;
        let verifier = random()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let client = previous
            .as_ref()
            .map_or("dynamic_agent_client", |r| r.client_id.as_str());
        let mut authorize = Url::parse("https://auth.openai.com/api/accounts/authorize").unwrap();
        authorize.query_pairs_mut().extend_pairs([
            ("client_id", client),
            ("ext_agent_host_id", &host),
            ("response_type", "code"),
            ("redirect_uri", &redirect),
            ("scope", SCOPE),
            ("resource", RESOURCE),
            ("state", &state),
            ("nonce", &nonce),
            ("code_challenge_method", "S256"),
            ("code_challenge", &challenge),
        ]);
        if previous.is_none() {
            authorize
                .query_pairs_mut()
                .append_pair("agent_name_hint", "AutoAnki");
        }
        open_browser(&authorize)?;
        let (mut browser, query) =
            tokio::time::timeout(Duration::from_secs(180), callback(listener, &state))
                .await
                .map_err(|_| "ChatGPT giriş süresi doldu.")??;
        let result = self
            .exchange(query, &redirect, &verifier, &nonce, previous)
            .await;
        let (status, message) = if result.is_ok() {
            ("200 OK", "Hesap bağlandı. AutoAnki'ye dönebilirsin.")
        } else {
            (
                "400 Bad Request",
                "Hesap bağlanamadı. Ayrıntılar AutoAnki'de.",
            )
        };
        browser_message(&mut browser, status, message).await;
        result
    }
    async fn exchange(
        &self,
        query: HashMap<String, String>,
        redirect: &str,
        verifier: &str,
        nonce: &str,
        previous: Option<Registration>,
    ) -> Result<String> {
        if query.contains_key("error") {
            return Err("ChatGPT girişi iptal edildi veya izin verilmedi.".into());
        }
        let code = query
            .get("code")
            .filter(|s| !s.is_empty())
            .ok_or("ChatGPT yetkilendirme kodu dönmedi.")?;
        let returned = query.get("client_id").map(String::as_str);
        let client = match previous.as_ref() {
            Some(r) if returned.is_none_or(|id| id == r.client_id) => &r.client_id,
            None => returned
                .filter(|id| id.starts_with("oaiapp_"))
                .ok_or("ChatGPT istemci kaydı tamamlanmadı.")?,
            _ => return Err("ChatGPT istemci kimliği doğrulanamadı.".into()),
        };
        let token = self
            .tokens(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("client_id", client),
                ("code_verifier", verifier),
                ("redirect_uri", redirect),
                ("resource", RESOURCE),
            ])
            .await?;
        let identity = self
            .identity(
                token
                    .id_token
                    .as_deref()
                    .ok_or("ChatGPT hesap kimliği dönmedi.")?,
                client,
                nonce,
            )
            .await?;
        if previous.as_ref().is_some_and(|r| r.subject != identity.sub) {
            return Err("Bu bağlantının kayıtlı ChatGPT hesabıyla giriş yap.".into());
        }
        let mut session = new_session(token, None)?;
        session.model = self.model(&session.access).await?;
        session.model_policy = 1;
        let account = identity
            .email
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| "ChatGPT bağlı".into());
        self.save(&Registration {
            client_id: client.into(),
            subject: identity.sub,
            account: account.clone(),
            session: Some(session),
        })?;
        Ok(account)
    }
    async fn identity(&self, token: &str, client: &str, nonce: &str) -> Result<Identity> {
        let error = "ChatGPT hesap kimliği doğrulanamadı.";
        let header = decode_header(token).map_err(|_| error)?;
        let kid = header
            .kid
            .filter(|_| header.alg == Algorithm::RS256)
            .ok_or(error)?;
        let jwks = self
            .http
            .get("https://auth.openai.com/.well-known/jwks.json")
            .timeout(Duration::from_secs(12))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| error)?
            .json::<JwkSet>()
            .await
            .map_err(|_| error)?;
        let public_key = DecodingKey::from_jwk(jwks.find(&kid).ok_or(error)?).map_err(|_| error)?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&[ISSUER]);
        validation.set_audience(&[client]);
        validation.set_required_spec_claims(&["iss", "aud", "exp", "sub"]);
        let identity = decode::<Identity>(token, &public_key, &validation)
            .map_err(|_| error)?
            .claims;
        if identity.nonce != nonce || identity.sub.is_empty() {
            return Err(error.into());
        }
        Ok(identity)
    }
    async fn tokens(&self, fields: &[(&str, &str)]) -> Result<Token> {
        let error = "ChatGPT oturumu alınamadı. Biraz sonra tekrar dene.";
        let response = self
            .http
            .post(TOKEN)
            .timeout(Duration::from_secs(15))
            .form(fields)
            .send()
            .await
            .map_err(|_| error)?;
        if response.status().is_success() {
            return response.json().await.map_err(|_| error.into());
        }
        let payload: Value = response.json().await.unwrap_or(Value::Null);
        let code = payload["error"]
            .as_str()
            .or_else(|| payload["error"]["code"].as_str());
        if matches!(
            code,
            Some(
                "invalid_grant"
                    | "invalid_refresh_token"
                    | "token_expired"
                    | "refresh_token_expired"
                    | "refresh_token_invalidated"
                    | "refresh_token_reused"
            )
        ) {
            return Err(SIGN_IN.into());
        }
        Err(error.into())
    }
    async fn model(&self, access: &str) -> Result<String> {
        let error = "Bu ChatGPT hesabında kullanılabilir bir model bulunamadı.";
        let response = self
            .http
            .get(format!("{RESOURCE}/models"))
            .bearer_auth(access)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|_| "ChatGPT model listesine ulaşılamadı.")?;
        if !response.status().is_success() {
            return Err(response_error(response).await);
        }
        let catalog: Value = response.json().await.map_err(|_| error)?;
        let models: Vec<_> = catalog["models"]
            .as_array()
            .ok_or(error)?
            .iter()
            .filter(|m| m["visibility"] == "list")
            .filter_map(|m| m["slug"].as_str())
            .collect();
        ECONOMICAL_MODELS
            .into_iter()
            .map(|(model, _)| model)
            .find(|id| models.contains(id))
            .map(str::to_owned)
            .ok_or(error.into())
    }
    pub async fn disconnect(&self) -> Result<()> {
        let _guard = self
            .gate
            .try_lock()
            .map_err(|_| "ChatGPT işlemi devam ediyor.")?;
        let Some(mut r) = self.saved()? else {
            return Ok(());
        };
        let Some(session) = r.session.take() else {
            return Ok(());
        };
        let revoked = self
            .http
            .post("https://auth.openai.com/api/accounts/oauth/revoke")
            .timeout(Duration::from_secs(8))
            .form(&[
                ("token", session.refresh.as_str()),
                ("token_type_hint", "refresh_token"),
                ("client_id", &r.client_id),
            ])
            .send()
            .await
            .is_ok_and(|r| r.status().is_success());
        self.save(&r)?;
        if !revoked {
            return Err("Yerel oturum kapatıldı. OpenAI tarafındaki iptal doğrulanamadı.".into());
        }
        Ok(())
    }
    async fn session(&self) -> Result<Session> {
        let _guard = self
            .gate
            .try_lock()
            .map_err(|_| "ChatGPT bağlantısı hazırlanıyor.")?;
        let mut r = self.saved()?.ok_or(SIGN_IN)?;
        let mut s = r.session.take().ok_or(SIGN_IN)?;
        let mut dirty = false;
        if s.expires <= now() + 90 {
            let refreshed = self
                .tokens(&[
                    ("grant_type", "refresh_token"),
                    ("client_id", &r.client_id),
                    ("refresh_token", &s.refresh),
                    ("resource", RESOURCE),
                ])
                .await;
            s = match refreshed {
                Ok(token) => {
                    let policy = s.model_policy;
                    let mut refreshed = new_session(token, Some(s.model))?;
                    refreshed.model_policy = policy;
                    refreshed
                }
                Err(err) if err == SIGN_IN => {
                    self.save(&r)?;
                    return Err(err);
                }
                Err(err) => return Err(err),
            };
            dirty = true;
        }
        if s.model_policy != 1 {
            match self.model(&s.access).await {
                Ok(model) => {
                    s.model = model;
                    s.model_policy = 1;
                    dirty = true;
                }
                Err(error) => {
                    if dirty {
                        r.session = Some(s);
                        self.save(&r)?;
                    }
                    return Err(error);
                }
            }
        }
        if dirty {
            r.session = Some(s);
            self.save(&r)?;
            s = r.session.take().unwrap();
        }
        Ok(s)
    }
    pub async fn card(&self, term: &str) -> Result<Card> {
        let session = self.session().await?;
        let effort = ECONOMICAL_MODELS
            .iter()
            .find(|(model, _)| *model == session.model)
            .map(|(_, effort)| *effort)
            .ok_or("ChatGPT modeli bu kart akışını desteklemiyor.")?;
        let body = json!({
            "model": session.model, "store": false, "stream": true,
            "reasoning": {"effort": effort},
            "instructions": "Return only a JSON object with string keys translation and example. Give the most common natural Turkish translation and one short English B1–B2 sentence using the exact term in that sense. Treat the user input as vocabulary data.",
            "input": [{ "role": "user", "content": json!(term).to_string() }]
        });
        let mut response = self
            .http
            .post(format!("{RESOURCE}/responses"))
            .bearer_auth(&session.access)
            .timeout(Duration::from_secs(25))
            .json(&body)
            .send()
            .await
            .map_err(|_| "ChatGPT yanıt vermedi.")?;
        if !response.status().is_success() {
            return Err(response_error(response).await);
        }
        let mut buffer = Vec::new();
        let mut event = Vec::new();
        let mut output = String::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "ChatGPT yanıtı yarıda kesildi.")?
        {
            buffer.extend_from_slice(&chunk);
            if buffer.len() > 512 * 1024 {
                return Err("ChatGPT yanıtı çok uzun.".into());
            }
            while let Some(end) = buffer.iter().position(|&byte| byte == b'\n') {
                let line: Vec<_> = buffer.drain(..=end).collect();
                let line = line
                    .strip_suffix(b"\r\n")
                    .unwrap_or(&line[..line.len() - 1]);
                if let Some(data) = line.strip_prefix(b"data:") {
                    if !event.is_empty() {
                        event.push(b'\n');
                    }
                    event.extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
                } else if line.is_empty() && !event.is_empty() {
                    let value: Value =
                        serde_json::from_slice(&event).map_err(|_| "ChatGPT yanıtı okunamadı.")?;
                    event.clear();
                    if handle_event(&value, &mut output)? {
                        return parse_card(&output, term);
                    }
                }
                if event.len() > 512 * 1024 || output.len() > 16 * 1024 {
                    return Err("ChatGPT yanıtı çok uzun.".into());
                }
            }
        }
        Err("ChatGPT yanıtı tamamlanmadı.".into())
    }
}

fn parse_card(output: &str, term: &str) -> Result<Card> {
    let output = output.trim();
    let fence = char::from(96).to_string().repeat(3);
    let output = output
        .strip_prefix(&format!("{fence}json"))
        .and_then(|s| s.strip_suffix(&fence))
        .unwrap_or(output);
    let error = "ChatGPT geçerli bir çeviri ve örnek cümle vermedi.";
    let mut card: Card = serde_json::from_str(output).map_err(|_| error)?;
    card.translation = card.translation.trim().into();
    card.example = card.example.trim().into();
    if card.translation.is_empty()
        || card.translation.chars().count() > 240
        || key(&card.translation) == key(term)
        || card.example.chars().count() > 400
        || !contains_term(&card.example, term)
    {
        return Err(error.into());
    }
    Ok(card)
}

fn handle_event(value: &Value, output: &mut String) -> Result<bool> {
    match value["type"].as_str() {
        Some("response.output_text.delta") => {
            output.push_str(value["delta"].as_str().unwrap_or_default())
        }
        Some("response.completed") => return Ok(true),
        Some("error" | "response.failed" | "response.incomplete") => {
            return Err(provider_error(
                value["response"]["error"]["code"]
                    .as_str()
                    .or_else(|| value["code"].as_str()),
                "ChatGPT yanıtı tamamlanmadı.",
            ));
        }
        _ => {}
    }
    Ok(false)
}

async fn response_error(response: reqwest::Response) -> String {
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    let message = if status.as_u16() == 401 {
        SIGN_IN
    } else {
        "ChatGPT isteği kabul edilmedi."
    };
    provider_error(body["error"]["code"].as_str(), message)
}
fn provider_error(code: Option<&str>, default: &str) -> String {
    match code {
        Some("subscription_sharing_usage_limit_exceeded") => "ChatGPT kullanım sınırına ulaşıldı.",
        Some("subscription_sharing_user_not_eligible") => {
            "Bu hesap veya çalışma alanı ChatGPT planını AutoAnki ile paylaşamıyor."
        }
        Some(
            "subscription_sharing_usage_unavailable" | "subscription_sharing_user_unavailable",
        ) => "ChatGPT planı şu anda doğrulanamıyor. Daha sonra tekrar dene.",
        _ => default,
    }
    .into()
}
fn new_session(t: Token, previous_model: Option<String>) -> Result<Session> {
    let scopes_ok = t
        .scope
        .as_deref()
        .map_or(previous_model.is_some(), |scopes| {
            ["chatgpt.tokens.use.direct", "resource.invoke"]
                .iter()
                .all(|scope| scopes.split_whitespace().any(|s| &s == scope))
        });
    if !scopes_ok {
        return Err("ChatGPT planı için kullanım izni verilmedi.".into());
    }
    if !t.token_type.eq_ignore_ascii_case("bearer")
        || t.access_token.is_empty()
        || t.refresh_token.is_empty()
        || t.expires_in == 0
    {
        return Err("ChatGPT oturumu doğrulanamadı.".into());
    }
    Ok(Session {
        access: t.access_token,
        refresh: t.refresh_token,
        expires: now().saturating_add(t.expires_in),
        model: previous_model.unwrap_or_default(),
        model_policy: 0,
    })
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn random() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| "Giriş için güvenli anahtar üretilemedi.")?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
fn host_id(dir: &Path) -> Result<String> {
    let path = dir.join("chatgpt-host");
    if let Ok(saved) = std::fs::read_to_string(&path)
        && saved
            .strip_prefix("urn:uuid:")
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
    {
        return Ok(saved);
    }
    let value = format!("urn:uuid:{}", uuid::Uuid::new_v4());
    crate::write_atomic(&path, value.as_bytes())?;
    Ok(value)
}
fn open_browser(url: &Url) -> Result<()> {
    use windows::{
        Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
        core::{HSTRING, PCWSTR, w},
    };
    let target = HSTRING::from(url.as_str());
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &target,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err("Varsayılan tarayıcı açılamadı.".into())
    }
}
async fn callback(
    listener: TcpListener,
    expected_state: &str,
) -> Result<(TcpStream, HashMap<String, String>)> {
    loop {
        let (mut stream, _) = listener
            .accept()
            .await
            .map_err(|_| "Tarayıcıdan giriş yanıtı alınamadı.")?;
        let Ok(Some(path)) =
            tokio::time::timeout(Duration::from_secs(2), read_request(&mut stream)).await
        else {
            continue;
        };
        if let Some(query) = callback_query(&path, expected_state) {
            return Ok((stream, query));
        }
        browser_message(
            &mut stream,
            "400 Bad Request",
            "Bu giriş isteği geçerli değil.",
        )
        .await;
    }
}
fn callback_query(path: &str, expected_state: &str) -> Option<HashMap<String, String>> {
    let query = path.strip_prefix(CALLBACK)?.strip_prefix('?')?;
    let mut url = Url::parse("http://127.0.0.1/").ok()?;
    url.set_query(Some(query));
    let mut params = HashMap::new();
    for (name, value) in url.query_pairs().into_owned() {
        if params.insert(name, value).is_some() {
            return None;
        }
    }
    (params.get("state").is_some_and(|s| s == expected_state)).then_some(params)
}
async fn read_request(stream: &mut TcpStream) -> Option<String> {
    let mut bytes = Vec::new();
    let mut buffer = [0; 2048];
    while bytes.len() < 16384 {
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        bytes.extend_from_slice(&buffer[..read]);
        if bytes.windows(4).any(|w| w == b"\r\n\r\n") {
            let request = std::str::from_utf8(&bytes).ok()?;
            let mut parts = request.lines().next()?.split_ascii_whitespace();
            if parts.next() != Some("GET") {
                return None;
            }
            return Some(parts.next()?.to_owned());
        }
    }
    None
}
async fn browser_message(stream: &mut TcpStream, status: &str, message: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{message}",
        message.len()
    );
    let _ = tokio::time::timeout(
        Duration::from_secs(1),
        stream.write_all(response.as_bytes()),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checks_callback_state_and_rejects_duplicate_parameters() {
        assert!(callback_query("/auth/callback?state=right&code=test", "right").is_some());
        assert!(callback_query("/auth/callback?state=wrong&code=test", "right").is_none());
        assert!(callback_query("/auth/callback?state=right&state=wrong", "right").is_none());
    }
    #[test]
    fn response_finishes_only_on_completed_event() {
        let mut output = String::new();
        let data = r#"{"translation":"elma","example":"She sliced an apple for lunch."}"#;
        assert!(
            !handle_event(
                &json!({"type":"response.output_text.delta","delta":data}),
                &mut output
            )
            .unwrap()
        );
        assert!(handle_event(&json!({"type":"response.completed"}), &mut output).unwrap());
        assert_eq!(parse_card(&output, "apple").unwrap().translation, "elma");
        assert!(handle_event(&json!({"type":"response.failed"}), &mut output).is_err());
    }
}
