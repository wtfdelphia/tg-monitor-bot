//! KEK 存量密文重包（提案 `docs/plan/proposals/KEK-rewrap-tool.md`）。
//!
//! 只换 DEK 的包裹层：`identity_secrets.dek_ciphertext` 用旧后端解开、用新后端
//! 重包，`kek_id` 同步改写；`secret_ciphertext` / `nonce` / `bot_session_*` /
//! `api_hash_ciphertext` 用同一个 DEK 加密，DEK 不变，无需触碰。
//!
//! 本模块只应由 `kek_rewrap` 受限角色执行（迁移 0065 授予的权限恰好是
//! `identities` 的定向读、`identity_secrets` 的 `dek_ciphertext` / `kek_id`
//! 两列读写）。写前必须用目标 KEK 回读验证解得开 —— 否则一次配错的
//! 目标后端会把存量凭据全部变成解不开的密文。

use sqlx::{PgPool, Row};
use tgm_core::kek::{Kek, KekContext};

/// 重包失败。任何一行失败即整批停止；已提交的租户不回滚，
/// 重跑时只处理仍为旧 `kek_id` 的行，天然续传。
#[derive(Debug, thiserror::Error)]
pub enum RewrapError {
    #[error("连接身份是 {0}，重包必须以 kek_rewrap 受限角色执行")]
    WrongRole(String),
    #[error("目标后端与源后端 kek_id 相同，无需重包")]
    SameKekId,
    #[error("源后端解开第 {0} 号身份失败：{1}")]
    SourceUnwrap(i64, tgm_core::kek::KekError),
    /// 写前回读失败：目标后端包出的密文自己解不开。该行未写入。
    #[error("目标后端回读验证失败，第 {0} 号身份未写入")]
    VerificationFailed(i64),
    #[error(transparent)]
    Kek(#[from] tgm_core::kek::KekError),
    #[error(transparent)]
    Query(#[from] sqlx::Error),
}

/// 一次重包运行的结果。只有计数与停止标志，不含任何密文或身份明细。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RewrapReport {
    /// `identity_secrets` 里仍带源 `kek_id` 且已被本轮看到的行数。
    pub scanned: i64,
    /// 实际改写成功的行数（dry-run 恒为 0）。
    pub rewrapped: i64,
    /// 命中 `max_rows` 提前停止。剩余行需带更大的上限重跑（续传安全）。
    pub stopped_by_rows: bool,
}

/// 执行一次重包。`execute = false` 时只统计并逐行验证旧后端可解，不写任何东西。
///
/// `max_rows` 只约束 execute：改写行数到达上限即停止并提交当前租户之前的
/// 进度，置 `stopped_by_rows`。dry-run 一律扫全量 —— 它要给出的正是
/// 「该设多大上限」的依据。
pub async fn run(
    pool: &PgPool,
    source: &dyn Kek,
    target: &dyn Kek,
    execute: bool,
    max_rows: i64,
) -> Result<RewrapReport, RewrapError> {
    let role: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(pool)
        .await?;
    if role != "kek_rewrap" {
        return Err(RewrapError::WrongRole(role));
    }
    if source.kek_id() == target.kek_id() {
        return Err(RewrapError::SameKekId);
    }
    let source_id = source.kek_id().to_owned();
    let tenants: Vec<i64> = sqlx::query_scalar("SELECT id FROM tenants ORDER BY id")
        .fetch_all(pool)
        .await?;
    let mut report = RewrapReport::default();
    for tenant in tenants {
        if report.stopped_by_rows {
            break;
        }
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT set_config('app.tenant_id', $1, true)")
            .bind(tenant.to_string())
            .execute(&mut *tx)
            .await?;
        let rows = sqlx::query(
            "SELECT i.id AS identity_id, s.dek_ciphertext
               FROM identity_secrets s
               JOIN identities i ON i.id = s.identity_id
              WHERE s.kek_id = $1
              ORDER BY i.id",
        )
        .bind(&source_id)
        .fetch_all(&mut *tx)
        .await?;
        report.scanned += rows.len() as i64;
        for row in rows {
            let identity_id: i64 = row.try_get("identity_id")?;
            let dek_ciphertext: Vec<u8> = row.try_get("dek_ciphertext")?;
            let context = KekContext::new(tenant, identity_id);
            let dek = source
                .unwrap(&dek_ciphertext, &context)
                .await
                .map_err(|error| RewrapError::SourceUnwrap(identity_id, error))?;
            if execute {
                if report.rewrapped >= max_rows {
                    report.stopped_by_rows = true;
                    break;
                }
                let new_ciphertext = target.wrap(&dek, &context).await?;
                // 写前回读：目标后端包出去的密文必须能被它自己解回同一个 DEK。
                // 解不开（Crypto 或别的后端错误）与解出不同的 DEK 同属验证失败 ——
                // 该行不得写入。
                let readback = target
                    .unwrap(&new_ciphertext, &context)
                    .await
                    .map_err(|_| RewrapError::VerificationFailed(identity_id))?;
                if readback.expose() != dek.expose() {
                    return Err(RewrapError::VerificationFailed(identity_id));
                }
                // 不碰 updated_at：重包不改凭据内容，列级授权面也保持最小
                let updated = sqlx::query(
                    "UPDATE identity_secrets
                        SET dek_ciphertext = $2, kek_id = $3
                      WHERE identity_id = $1 AND kek_id = $4",
                )
                .bind(identity_id)
                .bind(&new_ciphertext)
                .bind(target.kek_id())
                .bind(&source_id)
                .execute(&mut *tx)
                .await?;
                if updated.rows_affected() != 1 {
                    // kek_id 条件失配说明本事务内该行已被别的路径改写，
                    // 属于不该发生的并发形状；停下比继续安全。
                    return Err(RewrapError::VerificationFailed(identity_id));
                }
                report.rewrapped += 1;
            }
        }
        tx.commit().await?;
    }
    Ok(report)
}
