//! Bot Gateway 的无网络安全边界。
//!
//! Webhook 请求和 callback_data 都来自 Telegram 之外的可控输入：前者要先过
//! secret_token，后者只允许携带资源引用，租户范围必须从已认证上下文与数据库
//! 资源归属二次核对，不能从 callback_data 推导。

use std::sync::Arc;
use std::time::Duration;

use axum::{
    Router,
    body::Body,
    extract::{DefaultBodyLimit, Json, State},
    http::{HeaderMap, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use sqlx::PgPool;
use sqlx::types::chrono::{TimeZone, Utc};
use tgm_core::auth::{AuthContext, AuthSource, TenantRole};
use tgm_core::error::AppError;
use tgm_core::ids::{IdentityId, TenantId};
use tgm_core::kek::Kek;
use tgm_core::secret::Secret;
use tgm_db::credentials::CredentialError;
use tgm_db::repo::{
    CanonicalAdapter, CanonicalEventInput, CanonicalEventType, insert_canonical_event,
};
use tgm_db::tenant::tenant_tx;

use crate::delivery_runtime::load_bot_token;

pub const TELEGRAM_SECRET_TOKEN_HEADER: &str = "x-telegram-bot-api-secret-token";

#[derive(Clone)]
pub struct BotGatewayState {
    pub pool: PgPool,
    pub auth_pool: PgPool,
    pub secret_token: String,
    pub receiver_identity_id: IdentityId,
    pub receiver_tenant_id: Option<TenantId>,
}

pub fn router(state: BotGatewayState) -> Router {
    Router::new()
        .route("/webhook", post(webhook_ingest))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            authenticate_webhook,
        ))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .with_state(state)
}

pub async fn authenticate_webhook(
    State(state): State<BotGatewayState>,
    headers: HeaderMap,
    request: axum::http::Request<Body>,
    next: axum::middleware::Next,
) -> Response {
    let provided = headers
        .get(TELEGRAM_SECRET_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok());
    if verify_webhook_secret(&state.secret_token, provided).is_err() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    next.run(request).await
}

async fn webhook_ingest(
    State(state): State<BotGatewayState>,
    Json(update): Json<TelegramUpdate>,
) -> StatusCode {
    match ingest_update(
        &state.pool,
        state.receiver_identity_id,
        state.receiver_tenant_id,
        update,
    )
    .await
    {
        Ok(IngestOutcome::InvalidDate) => StatusCode::BAD_REQUEST,
        Ok(_) => StatusCode::NO_CONTENT,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// 摄入一条 Telegram 更新的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestOutcome {
    /// 新写入了一条规范化事件。
    Ingested,
    /// 幂等键已存在，重复的更新。
    Duplicate,
    /// 更新里没有可摄入的消息（非频道帖子），直接跳过。
    Skipped,
    /// 消息时间无效，永久跳过这条更新。
    InvalidDate,
}

/// 摄入一条 Telegram 更新（webhook 与 getUpdates 轮询共用）。
///
/// - 没有消息（非频道帖子）时返回 `Skipped`；
/// - 幂等键已存在时返回 `Duplicate`；
/// - 成功写入时返回 `Ingested`；
/// - 消息时间无效时返回 `InvalidDate`（调用方按永久跳过处理）；
/// - 数据库失败时返回 `Err`（调用方决定是否重试：webhook 返回 500，
///   轮询不推进 offset，稍后重试同一条更新）。
pub async fn ingest_update(
    pool: &PgPool,
    receiver_identity_id: IdentityId,
    receiver_tenant_id: Option<TenantId>,
    update: TelegramUpdate,
) -> Result<IngestOutcome, sqlx::Error> {
    let update_id = update.update_id;
    let Some((message, event_type)) = update.message() else {
        return Ok(IngestOutcome::Skipped);
    };

    match update_already_ingested(pool, receiver_identity_id, update_id).await {
        Ok(true) => return Ok(IngestOutcome::Duplicate),
        Ok(false) => {}
        Err(error) => {
            tracing::error!(error = %error, update_id, "读取 Telegram 幂等键失败");
            return Err(error);
        }
    }

    let message_date = match Utc.timestamp_opt(message.date, 0).single() {
        Some(value) => value,
        None => {
            tracing::warn!(update_id, "Telegram 消息时间无效，跳过");
            return Ok(IngestOutcome::InvalidDate);
        }
    };
    let edit_version =
        match next_edit_version(pool, receiver_identity_id, message, event_type).await {
            Ok(value) => value,
            Err(error) => {
                tracing::error!(error = %error, update_id, "读取 Telegram 编辑版本失败");
                return Err(error);
            }
        };
    let media = message.media();
    let event = CanonicalEventInput {
        receiver_tenant_id,
        adapter: CanonicalAdapter::Bot,
        receiver_identity_id,
        tg_chat_id: message.chat.id,
        tg_message_id: message.message_id,
        event_type,
        edit_version,
        update_id: Some(update_id),
        media_group_id: message.media_group_id.clone(),
        sender_id: message.sender_id(),
        message_date,
        text: message.text.clone(),
        caption: message.caption.clone(),
        media_type: media.media_type,
        content_hash: None,
        file_unique_id: media.file_unique_id,
        file_name: media.file_name,
        file_size: media.file_size,
        mime_type: media.mime_type,
        raw_file_id: media.raw_file_id,
    };

    match insert_canonical_event(pool, &event).await {
        Ok(_) => Ok(IngestOutcome::Ingested),
        Err(error) if is_constraint(&error, "uq_canonical_update") => {
            match same_webhook_event_exists(pool, &event).await {
                Ok(true) => Ok(IngestOutcome::Duplicate),
                Ok(false) => {
                    tracing::error!(
                        error = %error,
                        update_id,
                        "Telegram update_id 与另一条消息冲突"
                    );
                    Err(error)
                }
                Err(check_error) => {
                    tracing::error!(
                        error = %error,
                        check_error = %check_error,
                        update_id,
                        "核对 Telegram 幂等冲突失败"
                    );
                    Err(error)
                }
            }
        }
        Err(error) => {
            tracing::error!(error = %error, update_id, "写入 Telegram 规范化事件失败");
            Err(error)
        }
    }
}

/// 已摄入的最大 update_id（轮询 offset 的起点）。没有已摄入的更新时返回 `None`，
/// 此时 getUpdates 不带 offset，从最早未确认的更新开始拉。
pub async fn last_ingested_update_id(
    pool: &PgPool,
    receiver_identity_id: IdentityId,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar::<_, Option<i64>>(
        "SELECT MAX(update_id) FROM canonical_events WHERE receiver_identity_id = $1",
    )
    .bind(receiver_identity_id)
    .fetch_one(pool)
    .await
}

/// getUpdates 轮询配置（环境变量）。
///
/// - `TGM_BOT_GATEWAY_POLLING=true` 启用轮询（默认关闭，只走 webhook）。
/// - `TGM_BOT_GATEWAY_POLL_TIMEOUT_SECS`：长轮询超时秒数，默认 30（Telegram 上限 50）。
/// - `TGM_BOT_GATEWAY_POLL_BASE_URL`：Bot API 地址，默认 `https://api.telegram.org`。
#[derive(Debug, Clone)]
pub struct BotPollConfig {
    pub enabled: bool,
    pub base_url: String,
    pub timeout_secs: u64,
}

impl BotPollConfig {
    pub fn from_env() -> Self {
        let enabled = std::env::var("TGM_BOT_GATEWAY_POLLING").as_deref() == Ok("true");
        let timeout_secs = std::env::var("TGM_BOT_GATEWAY_POLL_TIMEOUT_SECS")
            .ok()
            .and_then(|raw| raw.parse::<u64>().ok())
            .unwrap_or(30)
            .clamp(0, 50);
        let base_url = std::env::var("TGM_BOT_GATEWAY_POLL_BASE_URL")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| crate::bot_console::TELEGRAM_BOT_API_DEFAULT_BASE_URL.to_owned());
        Self {
            enabled,
            base_url,
            timeout_secs,
        }
    }
}

/// getUpdates 响应体。`ok=false` 时 `result` 缺失，`error_code`/`description` 说明原因。
#[derive(Debug, Deserialize)]
pub struct GetUpdatesResponse {
    pub ok: bool,
    #[serde(default)]
    pub result: Vec<TelegramUpdate>,
    #[serde(default)]
    pub error_code: Option<i64>,
    #[serde(default)]
    pub description: Option<String>,
}

enum FetchOutcome {
    Updates(Vec<TelegramUpdate>),
    /// HTTP 401：Token 被拒绝（被吊销/换过），调用方清掉缓存重载。
    Unauthorized,
    TelegramError {
        code: i64,
        description: String,
    },
}

/// 一次 getUpdates 调用。只拉频道帖子（与 webhook 摄入的范围一致），
/// 长轮询超时由配置决定。Token 只出现在请求 URL 里，绝不记日志。
async fn fetch_updates(
    http: &reqwest::Client,
    config: &BotPollConfig,
    token: &str,
    offset: Option<i64>,
) -> Result<FetchOutcome, reqwest::Error> {
    let url = format!("{}/bot{token}/getUpdates", config.base_url);
    let mut request = http
        .get(url)
        .query(&[("timeout", config.timeout_secs)])
        .query(&[(
            "allowed_updates",
            "[\"channel_post\",\"edited_channel_post\"]",
        )]);
    if let Some(offset) = offset {
        request = request.query(&[("offset", offset)]);
    }
    let response = request.send().await?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Ok(FetchOutcome::Unauthorized);
    }
    let body = response.json::<GetUpdatesResponse>().await?;
    if !body.ok {
        return Ok(FetchOutcome::TelegramError {
            code: body.error_code.unwrap_or(0),
            description: body.description.unwrap_or_default(),
        });
    }
    Ok(FetchOutcome::Updates(body.result))
}

struct PollCredentials {
    tenant: TenantId,
    token: Secret<String>,
}

/// 读出轮询要用的 Bot Token。租户由调用方从 `TGM_DATA_BOT_TENANT_ID` 传入
/// （部署时配置），不在这里从 identities 表反查：identities 有 FORCE RLS，
/// app_user 的 tenant_isolation 策略用一参 current_setting('app.tenant_id')，
/// 裸池查询没设 app.tenant_id 会直接报错（PR #187 部署时实测）。
/// 身份不存在、没有凭据或租户不匹配时返回 `None`（调用方稍后重试，身份可能
/// 稍后才接入）；数据库/KEK 失败时返回 `Err`。
async fn load_poll_credentials(
    pool: &PgPool,
    kek: &dyn Kek,
    tenant: TenantId,
    identity: IdentityId,
) -> Result<Option<PollCredentials>, CredentialError> {
    let token = match load_bot_token(pool, kek, tenant, identity).await? {
        Some(Some(token)) => token,
        Some(None) => {
            tracing::warn!("getUpdates 轮询：身份凭据存在但 Token 无法解析");
            return Ok(None);
        }
        None => return Ok(None),
    };
    Ok(Some(PollCredentials { tenant, token }))
}

/// 睡眠一段时间，期间收到停机信号返回 `true`。
async fn sleep_or_shutdown(
    shutdown: &mut tokio::sync::watch::Receiver<bool>,
    duration: Duration,
) -> bool {
    if *shutdown.borrow() {
        return true;
    }
    tokio::select! {
        () = tokio::time::sleep(duration) => false,
        result = shutdown.changed() => result.is_err() || *shutdown.borrow(),
    }
}

/// getUpdates 轮询：为 bot-gateway 绑定的 Bot 身份拉取 Bot API 更新并摄入。
///
/// 与 webhook 共用 `ingest_update`。offset 从已摄入的最大 update_id 派生，
/// 重启后不重拉已摄入的更新；幂等键（receiver_identity_id + update_id）是
/// 第二道防线。Token 缓存后复用，401 时清掉重载；身份尚未接入时每 10 秒重试。
/// 网络/摄入失败时指数退避（1 秒起，最高 60 秒），成功后复位。
pub async fn run_polling(
    pool: PgPool,
    kek: Arc<dyn Kek>,
    receiver_identity_id: IdentityId,
    receiver_tenant_id: TenantId,
    config: BotPollConfig,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    let http = match reqwest::Client::builder()
        .timeout(Duration::from_secs(config.timeout_secs.saturating_add(10)))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            tracing::error!(error = %error, "getUpdates 轮询 HTTP 客户端构建失败");
            return;
        }
    };
    let mut offset = match last_ingested_update_id(&pool, receiver_identity_id).await {
        Ok(value) => value.map(|id| id.saturating_add(1)),
        Err(error) => {
            tracing::error!(error = %error, "getUpdates 轮询读取初始 offset 失败");
            return;
        }
    };
    tracing::info!(
        receiver_identity_id = receiver_identity_id.get(),
        offset = ?offset,
        "getUpdates 轮询已启动"
    );
    let mut creds: Option<PollCredentials> = None;
    let mut backoff = Duration::from_secs(1);
    loop {
        if *shutdown.borrow() {
            tracing::info!("getUpdates 轮询收到停机信号");
            return;
        }
        if creds.is_none() {
            match load_poll_credentials(&pool, &*kek, receiver_tenant_id, receiver_identity_id)
                .await
            {
                Ok(Some(loaded)) => {
                    creds = Some(loaded);
                    backoff = Duration::from_secs(1);
                }
                Ok(None) => {
                    tracing::warn!(
                        receiver_identity_id = receiver_identity_id.get(),
                        "getUpdates 轮询：身份没有可用的 Bot Token，10 秒后重试"
                    );
                    if sleep_or_shutdown(&mut shutdown, Duration::from_secs(10)).await {
                        return;
                    }
                    continue;
                }
                Err(error) => {
                    tracing::error!(
                        error = %error,
                        receiver_identity_id = receiver_identity_id.get(),
                        "getUpdates 轮询加载 Bot Token 失败"
                    );
                    if sleep_or_shutdown(&mut shutdown, backoff).await {
                        return;
                    }
                    backoff = backoff.saturating_mul(2).min(Duration::from_secs(60));
                    continue;
                }
            }
        }
        let Some(loaded) = creds.as_ref() else {
            continue;
        };
        let tenant = loaded.tenant;
        let token = loaded.token.expose().to_owned();
        match fetch_updates(&http, &config, &token, offset).await {
            Ok(FetchOutcome::Updates(updates)) => {
                backoff = Duration::from_secs(1);
                let mut failed = false;
                for update in updates {
                    let update_id = update.update_id;
                    match ingest_update(&pool, receiver_identity_id, Some(tenant), update).await {
                        Ok(_) => {
                            offset = Some(update_id.saturating_add(1));
                        }
                        Err(error) => {
                            tracing::error!(
                                error = %error,
                                update_id,
                                "getUpdates 轮询摄入失败，稍后重试"
                            );
                            failed = true;
                            break;
                        }
                    }
                }
                if failed {
                    if sleep_or_shutdown(&mut shutdown, backoff).await {
                        return;
                    }
                    backoff = backoff.saturating_mul(2).min(Duration::from_secs(60));
                }
            }
            Ok(FetchOutcome::Unauthorized) => {
                tracing::warn!("getUpdates 轮询：Bot Token 被拒绝，清除缓存重载");
                creds = None;
            }
            Ok(FetchOutcome::TelegramError { code, description }) => {
                tracing::error!(
                    code,
                    description = %description,
                    "getUpdates 轮询：Telegram 返回错误"
                );
                if sleep_or_shutdown(&mut shutdown, backoff).await {
                    return;
                }
                backoff = backoff.saturating_mul(2).min(Duration::from_secs(60));
            }
            Err(error) => {
                // reqwest::Error 的 Display 会带上完整请求 URL，而 getUpdates
                // 的 URL 里含 Bot Token（bot<token>/getUpdates）。去掉 URL
                // 再记日志，否则 Token 会进 journal（2026-12-10 实测泄漏）。
                tracing::error!(error = %error.without_url(), "getUpdates 轮询请求失败");
                if sleep_or_shutdown(&mut shutdown, backoff).await {
                    return;
                }
                backoff = backoff.saturating_mul(2).min(Duration::from_secs(60));
            }
        }
    }
}

async fn same_webhook_event_exists(
    pool: &PgPool,
    event: &CanonicalEventInput,
) -> Result<bool, sqlx::Error> {
    let existing = sqlx::query_as::<_, (i64, i64, String, i32)>(
        "SELECT tg_chat_id, tg_message_id, event_type, edit_version
           FROM canonical_events
          WHERE receiver_identity_id = $1
            AND update_id = $2",
    )
    .bind(event.receiver_identity_id)
    .bind(event.update_id)
    .fetch_optional(pool)
    .await?;

    Ok(
        existing.is_some_and(|(chat_id, message_id, event_type, edit_version)| {
            chat_id == event.tg_chat_id
                && message_id == event.tg_message_id
                && event_type == canonical_event_type_name(event.event_type)
                && edit_version == event.edit_version
        }),
    )
}

fn canonical_event_type_name(event_type: CanonicalEventType) -> &'static str {
    match event_type {
        CanonicalEventType::MessageCreated => "MESSAGE_CREATED",
        CanonicalEventType::MessageEdited => "MESSAGE_EDITED",
        CanonicalEventType::MessageDeleted => "MESSAGE_DELETED",
        CanonicalEventType::MediaGroupCompleted => "MEDIA_GROUP_COMPLETED",
        CanonicalEventType::SourcePermissionChanged => "SOURCE_PERMISSION_CHANGED",
    }
}

fn is_constraint(error: &sqlx::Error, constraint: &str) -> bool {
    matches!(error, sqlx::Error::Database(database) if database.constraint() == Some(constraint))
}

async fn update_already_ingested(
    pool: &PgPool,
    receiver_identity_id: IdentityId,
    update_id: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(
            SELECT 1
              FROM canonical_events
             WHERE receiver_identity_id = $1
               AND update_id = $2
        )",
    )
    .bind(receiver_identity_id)
    .bind(update_id)
    .fetch_one(pool)
    .await
}

async fn next_edit_version(
    pool: &PgPool,
    receiver_identity_id: IdentityId,
    message: &TelegramMessage,
    event_type: CanonicalEventType,
) -> Result<i32, sqlx::Error> {
    if event_type == CanonicalEventType::MessageCreated {
        return Ok(0);
    }
    sqlx::query_scalar::<_, i32>(
        "SELECT COALESCE(MAX(edit_version), -1) + 1
           FROM canonical_events
          WHERE receiver_identity_id = $1
            AND tg_chat_id = $2
            AND tg_message_id = $3",
    )
    .bind(receiver_identity_id)
    .bind(message.chat.id)
    .bind(message.message_id)
    .fetch_one(pool)
    .await
}

#[derive(Debug, Deserialize)]
pub struct TelegramUpdate {
    update_id: i64,
    channel_post: Option<TelegramMessage>,
    edited_channel_post: Option<TelegramMessage>,
}

impl TelegramUpdate {
    fn message(&self) -> Option<(&TelegramMessage, CanonicalEventType)> {
        if let Some(message) = self.channel_post.as_ref() {
            return Some((message, CanonicalEventType::MessageCreated));
        }
        self.edited_channel_post
            .as_ref()
            .map(|message| (message, CanonicalEventType::MessageEdited))
    }
}

#[derive(Debug, Deserialize)]
struct TelegramMessage {
    message_id: i64,
    date: i64,
    chat: TelegramChat,
    from: Option<TelegramUser>,
    sender_chat: Option<TelegramChat>,
    text: Option<String>,
    caption: Option<String>,
    media_group_id: Option<String>,
    photo: Option<Vec<TelegramFile>>,
    video: Option<TelegramFile>,
    audio: Option<TelegramFile>,
    document: Option<TelegramFile>,
    animation: Option<TelegramFile>,
    voice: Option<TelegramFile>,
    video_note: Option<TelegramFile>,
    sticker: Option<TelegramFile>,
}

impl TelegramMessage {
    fn sender_id(&self) -> Option<i64> {
        self.sender_chat
            .as_ref()
            .map(|chat| chat.id)
            .or_else(|| self.from.as_ref().map(|user| user.id))
    }

    fn media(&self) -> TelegramMedia {
        if let Some(photo) = self.photo.as_ref().and_then(|items| items.last()) {
            return photo.media("PHOTO");
        }
        for (file, media_type) in [
            (&self.video, "VIDEO"),
            (&self.audio, "AUDIO"),
            (&self.document, "DOCUMENT"),
            (&self.animation, "ANIMATION"),
            (&self.voice, "VOICE"),
            (&self.video_note, "VIDEO_NOTE"),
            (&self.sticker, "STICKER"),
        ] {
            if let Some(file) = file {
                return file.media(media_type);
            }
        }
        TelegramMedia::default()
    }
}

#[derive(Debug, Deserialize)]
struct TelegramChat {
    id: i64,
}

#[derive(Debug, Deserialize)]
struct TelegramUser {
    id: i64,
}

#[derive(Debug, Deserialize)]
struct TelegramFile {
    file_id: String,
    file_unique_id: String,
    file_size: Option<i64>,
    file_name: Option<String>,
    mime_type: Option<String>,
}

impl TelegramFile {
    fn media(&self, media_type: &str) -> TelegramMedia {
        TelegramMedia {
            media_type: Some(media_type.to_owned()),
            file_unique_id: Some(self.file_unique_id.clone()),
            file_name: self.file_name.clone(),
            file_size: self.file_size,
            mime_type: self.mime_type.clone(),
            raw_file_id: Some(self.file_id.clone()),
        }
    }
}

#[derive(Debug, Default)]
struct TelegramMedia {
    media_type: Option<String>,
    file_unique_id: Option<String>,
    file_name: Option<String>,
    file_size: Option<i64>,
    mime_type: Option<String>,
    raw_file_id: Option<String>,
}

pub async fn serve(
    pool: PgPool,
    auth_pool: PgPool,
    secret_token: String,
    receiver_identity_id: IdentityId,
    listener: tokio::net::TcpListener,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), std::io::Error> {
    let receiver_tenant_id = std::env::var("TGM_DATA_BOT_TENANT_ID").ok();
    let receiver_tenant_id = match receiver_tenant_id {
        Some(raw) => {
            let id = raw.parse::<i64>().map_err(std::io::Error::other)?;
            Some(
                sqlx::query_scalar::<_, TenantId>("SELECT id FROM tenants WHERE id=$1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .map_err(std::io::Error::other)?,
            )
        }
        None => None,
    };
    let app = router(BotGatewayState {
        pool,
        auth_pool,
        secret_token,
        receiver_identity_id,
        receiver_tenant_id,
    });
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
}

pub async fn list_member_contexts(
    pool: &PgPool,
    telegram_user_id: i64,
) -> Result<Vec<AuthContext>, AppError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT set_config('app.auth_user_id', $1, true)")
        .bind(telegram_user_id.to_string())
        .execute(&mut *tx)
        .await?;
    let records = sqlx::query_as::<_, (TenantId, String)>(
        "SELECT m.tenant_id, m.role
           FROM tenant_members m
           JOIN tenants t ON t.id = m.tenant_id
          WHERE m.user_id = $1
            AND t.status IN ('active', 'suspended')
          ORDER BY tenant_id",
    )
    .bind(telegram_user_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    if records.is_empty() {
        return Err(AppError::NotInvited);
    }
    records
        .into_iter()
        .map(|(tenant_id, role)| {
            let role = TenantRole::parse(&role).ok_or(AppError::Unauthenticated)?;
            Ok(AuthContext::new(
                tenant_id,
                telegram_user_id,
                role,
                AuthSource::Bot,
            ))
        })
        .collect()
}

pub async fn authorize_callback(
    pool: &PgPool,
    auth: AuthContext,
    callback_data: &str,
) -> Result<CallbackReference, AppError> {
    let reference = parse_callback_reference(callback_data).map_err(|_| AppError::NotFound)?;

    let tenant = auth.tenant_id();
    let resource_exists = tenant_tx(pool, tenant, |conn| {
        Box::pin(async move {
            tgm_db::lifecycle::require_active(conn, tenant).await?;
            let exists = match reference.resource {
                CallbackResource::Identity => {
                    sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(
                           SELECT 1 FROM identities
                            WHERE tenant_id = $1 AND id = $2
                         )",
                    )
                    .bind(tenant.get())
                    .bind(reference.resource_id)
                    .fetch_one(conn)
                    .await?
                }
                CallbackResource::Keyword => {
                    sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(
                           SELECT 1 FROM keywords
                            WHERE tenant_id = $1 AND id = $2
                         )",
                    )
                    .bind(tenant.get())
                    .bind(reference.resource_id)
                    .fetch_one(conn)
                    .await?
                }
                CallbackResource::Rule => {
                    sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(
                           SELECT 1 FROM rules
                            WHERE tenant_id = $1 AND id = $2
                         )",
                    )
                    .bind(tenant.get())
                    .bind(reference.resource_id)
                    .fetch_one(conn)
                    .await?
                }
                CallbackResource::Source => {
                    sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(
                           SELECT 1 FROM source_subscriptions
                            WHERE tenant_id = $1 AND id = $2
                         )",
                    )
                    .bind(tenant.get())
                    .bind(reference.resource_id)
                    .fetch_one(conn)
                    .await?
                }
                CallbackResource::Target => {
                    sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(
                           SELECT 1 FROM target_channels
                            WHERE tenant_id = $1 AND id = $2
                         )",
                    )
                    .bind(tenant.get())
                    .bind(reference.resource_id)
                    .fetch_one(conn)
                    .await?
                }
                CallbackResource::Task => {
                    sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(
                           SELECT 1 FROM delivery_tasks
                            WHERE tenant_id = $1 AND id = $2
                         )",
                    )
                    .bind(tenant.get())
                    .bind(reference.resource_id)
                    .fetch_one(conn)
                    .await?
                }
            };
            Ok(exists)
        })
    })
    .await?;
    if !resource_exists {
        return Err(AppError::NotFound);
    }
    Ok(reference)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebhookAuthError {
    InvalidExpectedSecret,
    MissingSecret,
    InvalidProvidedSecret,
    SecretMismatch,
}

pub fn verify_webhook_secret(
    expected: &str,
    provided: Option<&str>,
) -> Result<(), WebhookAuthError> {
    if !is_valid_secret_token(expected) {
        return Err(WebhookAuthError::InvalidExpectedSecret);
    }

    let provided = provided.ok_or(WebhookAuthError::MissingSecret)?;
    if !is_valid_secret_token(provided) {
        return Err(WebhookAuthError::InvalidProvidedSecret);
    }

    if constant_time_eq(expected.as_bytes(), provided.as_bytes()) {
        Ok(())
    } else {
        Err(WebhookAuthError::SecretMismatch)
    }
}

fn is_valid_secret_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut difference = (left.len() ^ right.len()) as u8;
    let width = left.len().max(right.len());
    for index in 0..width {
        let left_byte = left.get(index).copied().unwrap_or(0);
        let right_byte = right.get(index).copied().unwrap_or(0);
        difference |= left_byte ^ right_byte;
    }
    difference == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackResource {
    Identity,
    Keyword,
    Rule,
    Source,
    Target,
    Task,
}

impl CallbackResource {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "identity" => Some(Self::Identity),
            "keyword" => Some(Self::Keyword),
            "rule" => Some(Self::Rule),
            "source" => Some(Self::Source),
            "target" => Some(Self::Target),
            "task" => Some(Self::Task),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallbackReference {
    pub resource: CallbackResource,
    pub resource_id: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackReferenceError {
    InvalidShape,
    UnknownResource,
    InvalidResourceId,
    TenantSelectorNotAllowed,
}

pub fn parse_callback_reference(
    callback_data: &str,
) -> Result<CallbackReference, CallbackReferenceError> {
    if callback_data.contains("tenant") || callback_data.contains('=') {
        return Err(CallbackReferenceError::TenantSelectorNotAllowed);
    }

    let mut parts = callback_data.split(':');
    let resource = parts.next().ok_or(CallbackReferenceError::InvalidShape)?;
    let resource_id = parts.next().ok_or(CallbackReferenceError::InvalidShape)?;
    if parts.next().is_some() {
        return Err(CallbackReferenceError::InvalidShape);
    }

    let resource =
        CallbackResource::parse(resource).ok_or(CallbackReferenceError::UnknownResource)?;
    let resource_id = resource_id
        .parse::<i64>()
        .ok()
        .filter(|value| *value > 0)
        .ok_or(CallbackReferenceError::InvalidResourceId)?;

    Ok(CallbackReference {
        resource,
        resource_id,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use super::{
        CallbackReferenceError, GetUpdatesResponse, WebhookAuthError, parse_callback_reference,
        verify_webhook_secret,
    };

    #[test]
    fn getupdates_response_parses_channel_posts_and_ignores_other_updates() {
        let body = r#"{
            "ok": true,
            "result": [
                {
                    "update_id": 364264237,
                    "channel_post": {
                        "message_id": 5,
                        "date": 1760000000,
                        "chat": {"id": -1005866462672},
                        "sender_chat": {"id": -1005866462672},
                        "text": "凡人修仙传 更新到第几集了？"
                    }
                },
                {
                    "update_id": 364264238,
                    "my_chat_member": {
                        "chat": {"id": -1005866462672},
                        "from": {"id": 1},
                        "date": 1760000001,
                        "old_chat_member": {"status": "left"},
                        "new_chat_member": {"status": "administrator"}
                    }
                },
                {
                    "update_id": 364264239,
                    "edited_channel_post": {
                        "message_id": 5,
                        "date": 1760000002,
                        "chat": {"id": -1005866462672},
                        "sender_chat": {"id": -1005866462672},
                        "text": "凡人修仙传 更新到第几集了？（已编辑）"
                    }
                }
            ]
        }"#;
        let response: GetUpdatesResponse =
            serde_json::from_str(body).expect("getUpdates 响应解析失败");
        assert!(response.ok);
        assert_eq!(response.result.len(), 3);
        assert_eq!(response.result[0].update_id, 364264237);
        assert!(response.result[0].channel_post.is_some());
        assert!(response.result[1].channel_post.is_none());
        assert!(response.result[1].edited_channel_post.is_none());
        assert!(response.result[2].edited_channel_post.is_some());
    }

    #[test]
    fn getupdates_response_parses_telegram_error() {
        let body = r#"{
            "ok": false,
            "error_code": 401,
            "description": "Unauthorized: bot was blocked by the user"
        }"#;
        let response: GetUpdatesResponse =
            serde_json::from_str(body).expect("getUpdates 错误响应解析失败");
        assert!(!response.ok);
        assert_eq!(response.error_code, Some(401));
        assert_eq!(
            response.description.as_deref(),
            Some("Unauthorized: bot was blocked by the user")
        );
        assert!(response.result.is_empty());
    }

    #[test]
    fn webhook_requires_a_valid_secret_header() {
        assert_eq!(
            verify_webhook_secret("gateway-secret", None),
            Err(WebhookAuthError::MissingSecret)
        );
        assert_eq!(
            verify_webhook_secret("gateway-secret", Some("wrong-secret")),
            Err(WebhookAuthError::SecretMismatch)
        );
        assert_eq!(
            verify_webhook_secret("gateway-secret", Some("gateway-secret")),
            Ok(())
        );
    }

    #[test]
    fn webhook_rejects_invalid_secret_token_shapes() {
        assert_eq!(
            verify_webhook_secret("", Some("gateway-secret")),
            Err(WebhookAuthError::InvalidExpectedSecret)
        );
        assert_eq!(
            verify_webhook_secret("gateway-secret", Some("gateway secret")),
            Err(WebhookAuthError::InvalidProvidedSecret)
        );
        assert_eq!(
            verify_webhook_secret(&"a".repeat(257), Some("a")),
            Err(WebhookAuthError::InvalidExpectedSecret)
        );
    }

    #[test]
    fn callback_data_only_contains_a_resource_reference() {
        let reference = parse_callback_reference("rule:42").expect("callback 引用解析失败");
        assert_eq!(reference.resource_id, 42);

        assert_eq!(
            parse_callback_reference("rule:tenant_id=9001:42"),
            Err(CallbackReferenceError::TenantSelectorNotAllowed)
        );
        assert_eq!(
            parse_callback_reference("tenant_id:9001"),
            Err(CallbackReferenceError::TenantSelectorNotAllowed)
        );
    }

    #[test]
    fn callback_data_rejects_unknown_or_invalid_resources() {
        assert_eq!(
            parse_callback_reference("unknown:42"),
            Err(CallbackReferenceError::UnknownResource)
        );
        assert_eq!(
            parse_callback_reference("rule:0"),
            Err(CallbackReferenceError::InvalidResourceId)
        );
        assert_eq!(
            parse_callback_reference("rule:42:extra"),
            Err(CallbackReferenceError::InvalidShape)
        );
    }

    #[tokio::test]
    async fn poll_request_error_log_must_not_contain_bot_token() {
        // 2026-12-10 实测：reqwest::Error 的 Display 带完整 URL，getUpdates
        // 的 URL 里含 Bot Token，直接记日志会把 Token 写进 journal。
        // 轮询失败日志用 error.without_url()，这里锁住这个行为。
        let error = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("测试 HTTP 客户端构建失败")
            .get("http://127.0.0.1:1/bot123456:FAKETOKEN/getUpdates")
            .send()
            .await
            .expect_err("连接应被拒绝");
        let raw = error.to_string();
        assert!(
            raw.contains("FAKETOKEN"),
            "本测试依赖原始错误带 URL，若 reqwest 改了行为请重审：{raw}"
        );
        let redacted = error.without_url().to_string();
        assert!(
            !redacted.contains("FAKETOKEN"),
            "脱敏后的错误仍含 Token：{redacted}"
        );
    }
}
