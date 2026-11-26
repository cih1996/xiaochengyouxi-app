//! WeChat login for the Android app (WeChat Open Platform, mobile app OAuth).
//!
//! The app gets a one-time `code` from the WeChat SDK; only the server exchanges it, with the
//! AppSecret from `ORANGE_WECHAT_APP_SECRET`, for the user's openid/unionid.
//!
//! A WeChat identity that is not linked yet gets a short-lived ticket. With it the app either
//! - confirms a phone with an SMS code (`purpose=login`): an existing phone account is linked,
//!   an unknown phone signs up exactly like SMS login; or
//! - skips: a new account without a phone is created (placeholder `wx:<random>` in users.phone).
//! Accounts without a real phone can bind one later (`POST /me/phone`, SMS `purpose=bind`), and
//! signed-in users can bind/unbind WeChat in settings. One WeChat identity ↔ at most one account.
use super::*;

const TICKET_SECONDS: i64 = 600;

pub(super) fn initialize(db: &Connection) -> Result<(), ApiError> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS wechat_links(openid TEXT PRIMARY KEY,unionid TEXT,user_id INTEGER NOT NULL UNIQUE,created_at INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS wechat_tickets(ticket_hash TEXT PRIMARY KEY,openid TEXT NOT NULL,unionid TEXT,expires_at INTEGER NOT NULL);",
    )?;
    Ok(())
}

struct Credentials {
    app_id: String,
    secret: String,
}
fn credentials() -> Option<Credentials> {
    Some(Credentials { app_id: env_value("ORANGE_WECHAT_APP_ID")?, secret: env_value("ORANGE_WECHAT_APP_SECRET")? })
}
pub(super) fn enabled() -> bool {
    credentials().is_some()
}
pub(super) fn bound(db: &Connection, uid: i64) -> Result<bool, ApiError> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM wechat_links WHERE user_id=?1)", [uid], |r| r.get(0))?)
}

fn unavailable() -> ApiError {
    ApiError(StatusCode::SERVICE_UNAVAILABLE, "微信登录暂未开放".into(), None)
}
fn wechat_failed() -> ApiError {
    ApiError(StatusCode::BAD_GATEWAY, "微信授权失败，请重试".into(), None)
}

struct Identity {
    openid: String,
    unionid: Option<String>,
}
/// Exchanges the SDK code. WeChat's own error codes are logged server side only.
async fn exchange(code: &str) -> Result<Identity, ApiError> {
    let creds = credentials().ok_or_else(unavailable)?;
    let code = code.trim();
    if code.is_empty() || code.len() > 256 || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return Err(invalid("微信授权无效，请重试"));
    }
    let base = env_value("ORANGE_WECHAT_API_BASE").unwrap_or_else(|| "https://api.weixin.qq.com".into());
    let response = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string(), None))?
        .get(format!("{base}/sns/oauth2/access_token"))
        .query(&[("appid", creds.app_id.as_str()), ("secret", creds.secret.as_str()), ("code", code), ("grant_type", "authorization_code")])
        .send()
        .await
        .map_err(|e| {
            eprintln!("微信登录：换取 access_token 请求失败：{e}");
            wechat_failed()
        })?;
    let body: Value = response.json().await.map_err(|e| {
        eprintln!("微信登录：access_token 响应无法解析：{e}");
        wechat_failed()
    })?;
    identity_from(&body)
}
fn identity_from(body: &Value) -> Result<Identity, ApiError> {
    let openid = body["openid"].as_str().unwrap_or_default();
    if openid.is_empty() || openid.len() > 128 {
        eprintln!("微信登录：换取失败 errcode={} errmsg={}", body["errcode"], body["errmsg"]);
        return Err(match body["errcode"].as_i64() {
            Some(40029 | 40163 | 41008) => invalid("微信授权已失效，请重新点击微信登录"),
            _ => wechat_failed(),
        });
    }
    let unionid = body["unionid"].as_str().filter(|u| !u.is_empty() && u.len() <= 128).map(str::to_owned);
    Ok(Identity { openid: openid.to_owned(), unionid })
}

fn linked_user(db: &Connection, openid: &str) -> Result<Option<i64>, ApiError> {
    Ok(db.query_row("SELECT user_id FROM wechat_links WHERE openid=?1", [openid], |r| r.get(0)).optional()?)
}
fn ticket_hash(ticket: &str) -> String {
    Sha256::digest(ticket.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}
fn issue_ticket(db: &Connection, who: &Identity) -> Result<String, ApiError> {
    db.execute("DELETE FROM wechat_tickets WHERE expires_at<=?1", [now()])?;
    let ticket = format!("wxt_{}", Uuid::new_v4().simple());
    db.execute(
        "INSERT INTO wechat_tickets(ticket_hash,openid,unionid,expires_at) VALUES(?1,?2,?3,?4)",
        params![ticket_hash(&ticket), who.openid, who.unionid, now() + TICKET_SECONDS],
    )?;
    Ok(ticket)
}
fn peek_ticket(db: &Connection, ticket: &str) -> Result<Identity, ApiError> {
    db.query_row(
        "SELECT openid,unionid FROM wechat_tickets WHERE ticket_hash=?1 AND expires_at>?2",
        params![ticket_hash(ticket.trim()), now()],
        |r| Ok(Identity { openid: r.get(0)?, unionid: r.get(1)? }),
    )
    .optional()?
    .ok_or_else(|| invalid("微信授权已过期，请重新点击微信登录"))
}
/// Links inside the caller's transaction. Refuses when either side is already linked elsewhere.
fn link(tx: &Connection, uid: i64, who: &Identity) -> Result<(), ApiError> {
    if let Some(owner) = linked_user(tx, &who.openid)? {
        if owner == uid {
            return Ok(());
        }
        return Err(conflict("这个微信已绑定其他账号"));
    }
    if bound(tx, uid)? {
        return Err(conflict("该手机号已绑定其他微信，请用手机号登录后在设置里更换"));
    }
    tx.execute(
        "INSERT INTO wechat_links(openid,unionid,user_id,created_at) VALUES(?1,?2,?3,?4)",
        params![who.openid, who.unionid, uid, now()],
    )?;
    Ok(())
}

/// Same tail as a successful phone login: pending invitation, audit row, new session.
fn sign_in(mut db: Connection, context: &RequestContext, uid: i64, via: &str) -> Result<Value, ApiError> {
    let phone: String = db.query_row("SELECT phone FROM users WHERE id=?1", [uid], |r| r.get(0))?;
    let tx = db.transaction()?;
    invitations::consume_pending(&tx, uid)?;
    user_admin::behavior(&tx, context, Some(uid), Some(&phone), "login", "success", &uid.to_string(), None, json!({"via":via}))?;
    let result = new_session(&tx, uid)?;
    tx.commit()?;
    Ok(result)
}

#[derive(Deserialize)]
struct CodeInput {
    code: String,
}
async fn login(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    Json(input): Json<CodeInput>,
) -> ApiResult<Value> {
    let who = exchange(&input.code).await?;
    let db = open(&state)?;
    if let Some(uid) = linked_user(&db, &who.openid)? {
        return Ok(Json(sign_in(db, &context, uid, "wechat")?));
    }
    let ticket = issue_ticket(&db, &who)?;
    Ok(Json(json!({"need_phone":true,"wechat_ticket":ticket,"expires_in":TICKET_SECONDS})))
}

#[derive(Deserialize)]
struct BindPhoneInput {
    wechat_ticket: String,
    phone: String,
    code: String,
    #[serde(default)]
    captcha_id: Option<String>,
    #[serde(default)]
    captcha_answer: Option<String>,
}
/// First WeChat login: confirm a phone with an SMS login code, then link (or sign up) and sign in.
/// Wrong codes count toward the same IP+phone login guard as SMS login.
async fn bind_phone(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    Json(input): Json<BindPhoneInput>,
) -> ApiResult<Value> {
    if !enabled() {
        return Err(unavailable());
    }
    validate_phone(&input.phone)?;
    let mut db = open(&state)?;
    let who = peek_ticket(&db, &input.wechat_ticket)?;
    let guard_key = login_guard_key(&context, &input.phone);
    if captcha_required(&db, &guard_key)? {
        verify_login_captcha(&db, &guard_key, input.captcha_id.as_deref(), input.captcha_answer.as_deref())?;
    }
    if !sms_code_ok(&db, &input.phone, "login", &input.code)? {
        let needs_captcha = record_login_failure(&db, &guard_key)?;
        return Err(if needs_captcha {
            ApiError(StatusCode::TOO_MANY_REQUESTS, "尝试次数过多，请完成安全验证".into(), Some("LOGIN_CAPTCHA_REQUIRED"))
        } else {
            ApiError(StatusCode::UNAUTHORIZED, "手机号或验证码错误".into(), None)
        });
    }
    let tx = db.transaction()?;
    let existing: Option<i64> = tx.query_row("SELECT id FROM users WHERE phone=?1", [&input.phone], |r| r.get(0)).optional()?;
    let uid = match existing {
        Some(uid) => uid,
        None => create_phone_user(&tx, &context, &input.phone, "wechat")?,
    };
    link(&tx, uid, &who)?;
    tx.execute("DELETE FROM wechat_tickets WHERE ticket_hash=?1", [ticket_hash(input.wechat_ticket.trim())])?;
    tx.execute("DELETE FROM sms_codes WHERE phone=?1 AND purpose='login'", [&input.phone])?;
    user_admin::behavior(&tx, &context, Some(uid), Some(&input.phone), "wechat_bind", "success", &uid.to_string(), None, json!({"new_account":existing.is_none()}))?;
    tx.commit()?;
    clear_login_failures(&db, &guard_key)?;
    Ok(Json(sign_in(db, &context, uid, "wechat")?))
}

/// Settings: link WeChat to the signed-in account.
async fn bind_current(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    headers: HeaderMap,
    Json(input): Json<CodeInput>,
) -> ApiResult<Value> {
    let uid = account_auth(&open(&state)?, &headers)?;
    let who = exchange(&input.code).await?;
    let mut db = open(&state)?;
    let tx = db.transaction()?;
    link(&tx, uid, &who)?;
    user_admin::behavior(&tx, &context, Some(uid), None, "wechat_bind", "success", &uid.to_string(), None, json!({"from":"settings"}))?;
    tx.commit()?;
    Ok(Json(json!({"wechat_bound":true})))
}
async fn unbind_current(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    headers: HeaderMap,
) -> ApiResult<Value> {
    let db = open(&state)?;
    let uid = account_auth(&db, &headers)?;
    let phone: String = db.query_row("SELECT phone FROM users WHERE id=?1", [uid], |r| r.get(0))?;
    if phone.starts_with("wx:") {
        return Err(conflict("请先绑定手机号，再解绑微信"));
    }
    let removed = db.execute("DELETE FROM wechat_links WHERE user_id=?1", [uid])?;
    if removed > 0 {
        user_admin::behavior(&db, &context, Some(uid), None, "wechat_unbind", "success", &uid.to_string(), None, json!({}))?;
    }
    Ok(Json(json!({"wechat_bound":false})))
}

#[derive(Deserialize)]
struct TicketInput {
    wechat_ticket: String,
}
/// First WeChat login without a phone: create a phone-less account and sign in.
async fn skip_phone(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    Json(input): Json<TicketInput>,
) -> ApiResult<Value> {
    if !enabled() {
        return Err(unavailable());
    }
    let mut db = open(&state)?;
    let who = peek_ticket(&db, &input.wechat_ticket)?;
    let tx = db.transaction()?;
    let uid = match linked_user(&tx, &who.openid)? {
        Some(uid) => uid, // a parallel request already finished this ticket
        None => {
            let placeholder = format!("wx:{}", Uuid::new_v4().simple());
            let nickname = format!("小橙{}", &Uuid::new_v4().simple().to_string()[..4]);
            let uid = insert_user(&tx, &context, &placeholder, &nickname, "wechat")?;
            link(&tx, uid, &who)?;
            uid
        }
    };
    tx.execute("DELETE FROM wechat_tickets WHERE ticket_hash=?1", [ticket_hash(input.wechat_ticket.trim())])?;
    tx.commit()?;
    Ok(Json(sign_in(db, &context, uid, "wechat")?))
}

#[derive(Deserialize)]
struct PhoneInput {
    phone: String,
    code: String,
}
/// Settings: give an account without a real phone (WeChat-only or username) a phone number.
/// A number that already belongs to another account is refused; accounts are never merged.
async fn bind_account_phone(
    State(state): State<AppState>,
    Extension(context): Extension<RequestContext>,
    headers: HeaderMap,
    Json(input): Json<PhoneInput>,
) -> ApiResult<Value> {
    validate_phone(&input.phone)?;
    let mut db = open(&state)?;
    let uid = account_auth(&db, &headers)?;
    let current: String = db.query_row("SELECT phone FROM users WHERE id=?1", [uid], |r| r.get(0))?;
    if !hidden_phone(&current) {
        return Err(conflict("账号已绑定手机号"));
    }
    if !sms_code_ok(&db, &input.phone, "bind", &input.code)? {
        return Err(invalid("验证码错误或已过期，请重新获取"));
    }
    let tx = db.transaction()?;
    let taken: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE phone=?1)", [&input.phone], |r| r.get(0))?;
    if taken {
        return Err(conflict("该手机号已注册其他账号，可退出后用手机号登录"));
    }
    tx.execute("UPDATE users SET phone=?1 WHERE id=?2", params![input.phone, uid])?;
    tx.execute("DELETE FROM sms_codes WHERE phone=?1 AND purpose='bind'", [&input.phone])?;
    user_admin::behavior(&tx, &context, Some(uid), Some(&input.phone), "phone_bind", "success", &uid.to_string(), None, json!({}))?;
    tx.commit()?;
    Ok(Json(json!({"user":user(&db, uid)?})))
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/wechat", post(login))
        .route("/auth/wechat/bind-phone", post(bind_phone))
        .route("/auth/wechat/skip-phone", post(skip_phone))
        .route("/me/phone", post(bind_account_phone))
        .route("/me/wechat", post(bind_current).delete(unbind_current))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        initialize(&db).unwrap();
        db
    }
    fn who(openid: &str) -> Identity {
        Identity { openid: openid.into(), unionid: Some(format!("u-{openid}")) }
    }

    #[test]
    fn one_wechat_per_account_and_one_account_per_wechat() {
        let db = db();
        link(&db, 1, &who("o-a")).unwrap();
        link(&db, 1, &who("o-a")).unwrap(); // relinking the same pair is a no-op
        assert_eq!(linked_user(&db, "o-a").unwrap(), Some(1));
        assert!(link(&db, 2, &who("o-a")).is_err(), "WeChat already on account 1");
        assert!(link(&db, 1, &who("o-b")).is_err(), "account 1 already has a WeChat");
        assert!(bound(&db, 1).unwrap() && !bound(&db, 2).unwrap());
    }

    #[test]
    fn tickets_are_hashed_and_expire() {
        let db = db();
        let ticket = issue_ticket(&db, &who("o-t")).unwrap();
        let stored: String = db.query_row("SELECT ticket_hash FROM wechat_tickets", [], |r| r.get(0)).unwrap();
        assert_ne!(stored, ticket);
        assert_eq!(peek_ticket(&db, &ticket).unwrap().openid, "o-t");
        assert!(peek_ticket(&db, "wxt_wrong").is_err());
        db.execute("UPDATE wechat_tickets SET expires_at=?1", [now() - 1]).unwrap();
        assert!(peek_ticket(&db, &ticket).is_err());
    }

    #[test]
    fn wechat_errors_never_yield_an_identity() {
        assert!(identity_from(&json!({"errcode":40029,"errmsg":"invalid code"})).is_err());
        let ok = identity_from(&json!({"openid":"o-x","unionid":"","access_token":"t"})).unwrap();
        assert_eq!(ok.openid, "o-x");
        assert!(ok.unionid.is_none());
    }
}
