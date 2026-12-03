//! KEK 存量密文重包的受限角色测试（提案 docs/plan/proposals/KEK-rewrap-tool.md §五）。
//!
//! 两个「后端」都用 `EnvKek` 换 `kek_id` 包装出来 —— 重包只验证包裹层的
//! 换绑，不依赖真实 KMS / OpenBao。`identity_secrets` 的写入经 `app_user`
//! 走生产路径，重包与受限断言经 `kek_rewrap` 连接执行。
#![allow(clippy::expect_used, clippy::panic)]

mod support;

use async_trait::async_trait;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use std::sync::atomic::{AtomicUsize, Ordering};
use tgm_core::ids::{IdentityId, TenantId};
use tgm_core::kek::{DEK_LEN, EnvKek, Kek, KekContext, KekError};
use tgm_core::profile::Profile;
use tgm_core::secret::Secret;
use tgm_db::credentials::{load_identity_secret, store_identity_secret};
use tgm_db::kek_rewrap::{self, RewrapError};

const OLD_KEK_B64: &str = "WlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlo=";
const NEW_KEK_B64: &str = "qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqo=";

/// 换 `kek_id` 的 EnvKek：两个实例共用同一算法，只以 `kek_id` 区分「后端」，
/// 模拟从旧后端（如 `kms:<arn>`）迁到新后端（如 `openbao:<key>:v1`）。
struct RenamedKek {
    inner: EnvKek,
    kek_id: &'static str,
}

impl RenamedKek {
    fn new(key_b64: &str, kek_id: &'static str) -> Self {
        Self {
            inner: EnvKek::new(Profile::Development, key_b64).expect("构造 EnvKek 失败"),
            kek_id,
        }
    }
}

#[async_trait]
impl Kek for RenamedKek {
    async fn wrap(
        &self,
        dek: &Secret<[u8; DEK_LEN]>,
        context: &KekContext,
    ) -> Result<Vec<u8>, KekError> {
        self.inner.wrap(dek, context).await
    }
    async fn unwrap(
        &self,
        ciphertext: &[u8],
        context: &KekContext,
    ) -> Result<Secret<[u8; DEK_LEN]>, KekError> {
        self.inner.unwrap(ciphertext, context).await
    }
    fn kek_id(&self) -> &str {
        self.kek_id
    }
}

/// 回读故意失败的「目标后端」：wrap 正常、unwrap 一律拒绝，
/// 用来验证写前回读失败时行不被改写。
struct ReadbackBrokenKek {
    inner: EnvKek,
}

#[async_trait]
impl Kek for ReadbackBrokenKek {
    async fn wrap(
        &self,
        dek: &Secret<[u8; DEK_LEN]>,
        context: &KekContext,
    ) -> Result<Vec<u8>, KekError> {
        self.inner.wrap(dek, context).await
    }
    async fn unwrap(
        &self,
        _ciphertext: &[u8],
        _context: &KekContext,
    ) -> Result<Secret<[u8; DEK_LEN]>, KekError> {
        Err(KekError::Crypto)
    }
    fn kek_id(&self) -> &str {
        "broken:target:v1"
    }
}

struct ReadbackFailsAfterKek {
    inner: EnvKek,
    calls: AtomicUsize,
    fail_on: usize,
}

#[async_trait]
impl Kek for ReadbackFailsAfterKek {
    async fn wrap(
        &self,
        dek: &Secret<[u8; DEK_LEN]>,
        context: &KekContext,
    ) -> Result<Vec<u8>, KekError> {
        self.inner.wrap(dek, context).await
    }

    async fn unwrap(
        &self,
        ciphertext: &[u8],
        context: &KekContext,
    ) -> Result<Secret<[u8; DEK_LEN]>, KekError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if call == self.fail_on {
            return Err(KekError::Crypto);
        }
        self.inner.unwrap(ciphertext, context).await
    }

    fn kek_id(&self) -> &str {
        "new:backend:v1"
    }
}

async fn rewrap_pool(admin: &support::AdminOnlyPool) -> PgPool {
    let options = admin
        .raw()
        .connect_options()
        .as_ref()
        .clone()
        .username("kek_rewrap")
        .password("krpw");
    PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .expect("以 kek_rewrap 受限角色连接失败")
}

async fn seed_tenant(admin: &support::AdminOnlyPool, name: &str, owner: i64) -> TenantId {
    sqlx::query_scalar::<_, TenantId>(
        "INSERT INTO tenants (name, owner_user_id) VALUES ($1, $2) RETURNING id",
    )
    .bind(name)
    .bind(owner)
    .fetch_one(admin.raw())
    .await
    .expect("创建租户失败")
}

async fn seed_identity(admin: &support::AdminOnlyPool, tenant: TenantId) -> IdentityId {
    sqlx::query_scalar::<_, IdentityId>(
        "INSERT INTO identities (kind, tenant_id, status) VALUES ('bot', $1, 'offline') RETURNING id",
    )
    .bind(tenant)
    .fetch_one(admin.raw())
    .await
    .expect("创建身份失败")
}

async fn store(app: &PgPool, kek: &dyn Kek, tenant: TenantId, identity: IdentityId, value: &[u8]) {
    store_identity_secret(app, kek, tenant, identity, &Secret::new(value.to_vec()))
        .await
        .expect("写入凭据失败");
}

async fn row_of(admin: &support::AdminOnlyPool, identity: IdentityId) -> (Vec<u8>, String) {
    sqlx::query_as("SELECT dek_ciphertext, kek_id FROM identity_secrets WHERE identity_id = $1")
        .bind(identity)
        .fetch_one(admin.raw())
        .await
        .expect("取行失败")
}

async fn sealed_columns(
    admin: &support::AdminOnlyPool,
    identity: IdentityId,
) -> (Vec<u8>, Vec<u8>) {
    sqlx::query_as("SELECT secret_ciphertext, nonce FROM identity_secrets WHERE identity_id = $1")
        .bind(identity)
        .fetch_one(admin.raw())
        .await
        .expect("取密文列失败")
}

#[sqlx::test(migrations = "../../migrations-test")]
async fn execute_rewraps_only_the_dek_wrapping(admin: PgPool) {
    let (app, admin) = support::pools(admin).await;
    support::assert_role(&app, "app_user").await;
    let tenant = seed_tenant(&admin, "rewrap-basic", 6801).await;
    let identity = seed_identity(&admin, tenant).await;
    let source = RenamedKek::new(OLD_KEK_B64, "old:backend:v1");
    let target = RenamedKek::new(NEW_KEK_B64, "new:backend:v1");
    store(&app, &source, tenant, identity, b"token-basic").await;
    let sealed_before = sealed_columns(&admin, identity).await;

    let rewrap = rewrap_pool(&admin).await;
    support::assert_role(&rewrap, "kek_rewrap").await;
    let report = kek_rewrap::run(&rewrap, &source, &target, true, 100)
        .await
        .expect("重包失败");
    assert_eq!(
        report,
        kek_rewrap::RewrapReport {
            scanned: 1,
            rewrapped: 1,
            stopped_by_rows: false,
        }
    );

    let (_, kek_id) = row_of(&admin, identity).await;
    assert_eq!(kek_id, "new:backend:v1", "kek_id 必须换成目标后端");

    // 只有 DEK 包裹层变：凭据密文与 nonce 一字不动
    let sealed_after = sealed_columns(&admin, identity).await;
    assert_eq!(sealed_before, sealed_after, "重包不得触碰凭据密文与 nonce");

    // 目标后端下仍走生产读取路径
    let back = load_identity_secret(&app, &target, tenant, identity)
        .await
        .expect("目标后端读取失败")
        .expect("应当读到凭据");
    assert_eq!(back.expose().as_slice(), b"token-basic");
    assert!(
        matches!(
            load_identity_secret(&app, &source, tenant, identity)
                .await
                .expect_err("旧后端必须解不开重包后的行"),
            tgm_db::credentials::CredentialError::KekMismatch
        ),
        "重包后旧后端必须因 kek_id 不符被拒"
    );
}

#[sqlx::test(migrations = "../../migrations-test")]
async fn dry_run_verifies_and_writes_nothing(admin: PgPool) {
    let (app, admin) = support::pools(admin).await;
    let tenant = seed_tenant(&admin, "rewrap-dry", 6802).await;
    let identity = seed_identity(&admin, tenant).await;
    let source = RenamedKek::new(OLD_KEK_B64, "old:backend:v1");
    let target = RenamedKek::new(NEW_KEK_B64, "new:backend:v1");
    store(&app, &source, tenant, identity, b"token-dry").await;
    let before = row_of(&admin, identity).await;

    let rewrap = rewrap_pool(&admin).await;
    let report = kek_rewrap::run(&rewrap, &source, &target, false, 0)
        .await
        .expect("dry-run 失败");
    assert_eq!(report.scanned, 1);
    assert_eq!(report.rewrapped, 0);

    let after = row_of(&admin, identity).await;
    assert_eq!(before, after, "dry-run 不得改写任何列");
}

#[sqlx::test(migrations = "../../migrations-test")]
async fn max_rows_stops_and_rerun_continues(admin: PgPool) {
    let (app, admin) = support::pools(admin).await;
    let tenant = seed_tenant(&admin, "rewrap-resume", 6803).await;
    let identities = vec![
        seed_identity(&admin, tenant).await,
        seed_identity(&admin, tenant).await,
        seed_identity(&admin, tenant).await,
    ];
    let source = RenamedKek::new(OLD_KEK_B64, "old:backend:v1");
    let target = RenamedKek::new(NEW_KEK_B64, "new:backend:v1");
    for identity in &identities {
        store(&app, &source, tenant, *identity, b"token-resume").await;
    }

    let rewrap = rewrap_pool(&admin).await;
    let first = kek_rewrap::run(&rewrap, &source, &target, true, 1)
        .await
        .expect("第一轮重包失败");
    assert_eq!(first.rewrapped, 1);
    assert!(first.stopped_by_rows, "命中上限必须置停止标志");

    let second = kek_rewrap::run(&rewrap, &source, &target, true, 100)
        .await
        .expect("第二轮重包失败");
    assert_eq!(
        second,
        kek_rewrap::RewrapReport {
            scanned: 2,
            rewrapped: 2,
            stopped_by_rows: false,
        },
        "续传只处理仍为旧 kek_id 的行"
    );
    for identity in &identities {
        let (_, kek_id) = row_of(&admin, *identity).await;
        assert_eq!(kek_id, "new:backend:v1");
    }
}

#[sqlx::test(migrations = "../../migrations-test")]
async fn failure_after_committed_tenant_preserves_prior_work_and_resumes(admin: PgPool) {
    let (app, admin) = support::pools(admin).await;
    let first_tenant = seed_tenant(&admin, "rewrap-partial-a", 6810).await;
    let second_tenant = seed_tenant(&admin, "rewrap-partial-b", 6811).await;
    let first_identity = seed_identity(&admin, first_tenant).await;
    let second_identities = [
        seed_identity(&admin, second_tenant).await,
        seed_identity(&admin, second_tenant).await,
    ];
    let source = RenamedKek::new(OLD_KEK_B64, "old:backend:v1");
    let target = RenamedKek::new(NEW_KEK_B64, "new:backend:v1");
    store(
        &app,
        &source,
        first_tenant,
        first_identity,
        b"token-partial-a",
    )
    .await;
    store(
        &app,
        &source,
        second_tenant,
        second_identities[0],
        b"token-partial-b0",
    )
    .await;
    store(
        &app,
        &source,
        second_tenant,
        second_identities[1],
        b"token-partial-b1",
    )
    .await;

    let interrupted = ReadbackFailsAfterKek {
        inner: EnvKek::new(Profile::Development, NEW_KEK_B64).expect("构造目标 KEK 失败"),
        calls: AtomicUsize::new(0),
        fail_on: 3,
    };
    let rewrap = rewrap_pool(&admin).await;
    let error = kek_rewrap::run(&rewrap, &source, &interrupted, true, 100)
        .await
        .expect_err("第二个租户中回读失败应停止批次");
    assert!(
        matches!(error, RewrapError::VerificationFailed(id) if id == second_identities[1].get()),
        "{error:?}"
    );

    assert_eq!(row_of(&admin, first_identity).await.1, "new:backend:v1");
    for identity in second_identities {
        assert_eq!(row_of(&admin, identity).await.1, "old:backend:v1");
    }

    let resumed = kek_rewrap::run(&rewrap, &source, &target, true, 100)
        .await
        .expect("失败后续跑应只处理剩余旧 KEK 行");
    assert_eq!(resumed.scanned, 2);
    assert_eq!(resumed.rewrapped, 2);
    assert_eq!(row_of(&admin, first_identity).await.1, "new:backend:v1");

    for (tenant, identity, expected) in [
        (first_tenant, first_identity, b"token-partial-a".as_slice()),
        (
            second_tenant,
            second_identities[0],
            b"token-partial-b0".as_slice(),
        ),
        (
            second_tenant,
            second_identities[1],
            b"token-partial-b1".as_slice(),
        ),
    ] {
        let value = load_identity_secret(&app, &target, tenant, identity)
            .await
            .expect("目标 KEK 读取失败")
            .expect("续跑后的凭据缺失");
        assert_eq!(value.expose().as_slice(), expected);
    }
}

#[sqlx::test(migrations = "../../migrations-test")]
async fn run_refuses_any_role_other_than_kek_rewrap(admin: PgPool) {
    let (app, _admin) = support::pools(admin).await;
    let source = RenamedKek::new(OLD_KEK_B64, "old:backend:v1");
    let target = RenamedKek::new(NEW_KEK_B64, "new:backend:v1");
    let err = kek_rewrap::run(&app, &source, &target, false, 100)
        .await
        .expect_err("业务角色不得执行重包");
    match err {
        RewrapError::WrongRole(role) => assert_eq!(role, "app_user"),
        other => panic!("期望 WrongRole，得到 {other:?}"),
    }
}

#[sqlx::test(migrations = "../../migrations-test")]
async fn verification_failure_leaves_the_row_untouched(admin: PgPool) {
    let (app, admin) = support::pools(admin).await;
    let tenant = seed_tenant(&admin, "rewrap-verify", 6804).await;
    let identity = seed_identity(&admin, tenant).await;
    let source = RenamedKek::new(OLD_KEK_B64, "old:backend:v1");
    store(&app, &source, tenant, identity, b"token-verify").await;
    let before = row_of(&admin, identity).await;
    let broken = ReadbackBrokenKek {
        inner: EnvKek::new(Profile::Development, NEW_KEK_B64).expect("构造失败"),
    };

    let rewrap = rewrap_pool(&admin).await;
    let err = kek_rewrap::run(&rewrap, &source, &broken, true, 100)
        .await
        .expect_err("回读失败必须报错");
    assert!(
        matches!(err, RewrapError::VerificationFailed(id) if id == identity.get()),
        "{err:?}"
    );
    let after = row_of(&admin, identity).await;
    assert_eq!(before, after, "验证失败的行不得被改写");
}

#[sqlx::test(migrations = "../../migrations-test")]
async fn restricted_role_cannot_touch_other_secret_columns(admin: PgPool) {
    let (app, admin) = support::pools(admin).await;
    let tenant = seed_tenant(&admin, "rewrap-grants", 6805).await;
    let identity = seed_identity(&admin, tenant).await;
    let source = RenamedKek::new(OLD_KEK_B64, "old:backend:v1");
    store(&app, &source, tenant, identity, b"token-grants").await;

    let rewrap = rewrap_pool(&admin).await;
    for denied in [
        "SELECT nonce FROM identity_secrets WHERE identity_id = $1",
        "SELECT secret_ciphertext FROM identity_secrets WHERE identity_id = $1",
        "SELECT api_hash_ciphertext FROM identity_secrets WHERE identity_id = $1",
    ] {
        let err = sqlx::query(denied)
            .bind(identity)
            .fetch_optional(&rewrap)
            .await
            .expect_err(&format!("越权读取必须被拒：{denied}"));
        let text = err.to_string();
        assert!(text.contains("permission denied"), "{text}");
    }
    let err = sqlx::query(
        "UPDATE identity_secrets SET secret_ciphertext = '\\x00' WHERE identity_id = $1",
    )
    .bind(identity)
    .execute(&rewrap)
    .await
    .expect_err("越权写入必须被拒");
    assert!(err.to_string().contains("permission denied"), "{err}");
}

#[sqlx::test(migrations = "../../migrations-test")]
async fn rewrap_invalidates_target_probes_via_the_trigger(admin: PgPool) {
    let (app, admin) = support::pools(admin).await;
    let tenant = seed_tenant(&admin, "rewrap-probe", 6808).await;
    let identity = seed_identity(&admin, tenant).await;
    let other_tenant = seed_tenant(&admin, "rewrap-probe-other", 6809).await;
    let other_identity = seed_identity(&admin, other_tenant).await;
    let source = RenamedKek::new(OLD_KEK_B64, "old:backend:v1");
    let target = RenamedKek::new(NEW_KEK_B64, "new:backend:v1");
    store(&app, &source, tenant, identity, b"token-probe").await;

    sqlx::query(
        "INSERT INTO target_channels
            (tenant_id, sender_identity_id, tg_chat_id, probe_state, can_send, checked_at,
             content_protected, bot_role, probe_generation)
         VALUES ($1, $2, 990001, 'SUCCEEDED', true, now(), false, 'administrator', 7),
                ($3, $4, 990002, 'SUCCEEDED', true, now(), false, 'administrator', 11)",
    )
    .bind(tenant)
    .bind(identity)
    .bind(other_tenant)
    .bind(other_identity)
    .execute(admin.raw())
    .await
    .expect("建目标频道失败");

    let rewrap = rewrap_pool(&admin).await;
    support::assert_role(&rewrap, "kek_rewrap").await;
    support::assert_not_bypassrls(&rewrap).await;
    let report = kek_rewrap::run(&rewrap, &source, &target, true, 100)
        .await
        .expect("重包失败");
    assert_eq!(report.rewrapped, 1);

    let probes: Vec<(i64, String, bool)> = sqlx::query_as(
        "SELECT probe_generation, probe_state,
                can_send IS NULL AND checked_at IS NULL AND content_protected IS NULL AND bot_role IS NULL
           FROM target_channels
          ORDER BY tenant_id",
    )
    .fetch_all(admin.raw())
    .await
    .expect("取探针状态失败");
    assert_eq!(
        probes,
        [
            (8, "PENDING".to_owned(), true),
            (11, "SUCCEEDED".to_owned(), false),
        ],
        "重包必须只推进当前身份的探针代次并清空旧结果"
    );

    let mut tx = rewrap.begin().await.expect("开启租户事务失败");
    let without_context: i64 =
        sqlx::query_scalar("SELECT count(probe_generation) FROM target_channels")
            .fetch_one(&mut *tx)
            .await
            .expect("查询无上下文的目标失败");
    assert_eq!(without_context, 0);
    sqlx::query("SELECT set_config('app.tenant_id', $1, true)")
        .bind(tenant.get().to_string())
        .execute(&mut *tx)
        .await
        .expect("设置上下文失败");
    let visible: Vec<TenantId> = sqlx::query_scalar("SELECT tenant_id FROM target_channels")
        .fetch_all(&mut *tx)
        .await
        .expect("查询当前租户的目标失败");
    assert_eq!(visible, [tenant]);
    tx.rollback().await.expect("结束租户事务失败");
}

#[sqlx::test(migrations = "../../migrations-test")]
async fn identities_read_is_bound_to_the_tenant_context(admin: PgPool) {
    let (_app, admin) = support::pools(admin).await;
    let tenant = seed_tenant(&admin, "rewrap-policy", 6806).await;
    let _identity = seed_identity(&admin, tenant).await;

    let rewrap = rewrap_pool(&admin).await;
    let without_context: i64 = sqlx::query_scalar("SELECT count(*) FROM identities")
        .fetch_one(&rewrap)
        .await
        .expect("查询失败");
    assert_eq!(without_context, 0, "未设租户上下文必须读不到任何身份");

    // 单连接上先设上下文再查：策略按当前会话上下文放行
    let mut conn = rewrap.acquire().await.expect("取连接失败");
    sqlx::query("SELECT set_config('app.tenant_id', $1, false)")
        .bind(tenant.get().to_string())
        .execute(&mut *conn)
        .await
        .expect("设置上下文失败");
    let visible: i64 = sqlx::query_scalar("SELECT count(*) FROM identities")
        .fetch_one(&mut *conn)
        .await
        .expect("查询失败");
    assert_eq!(visible, 1, "设置上下文后只应看到该租户的身份");

    // 跨租户：换另一个租户的上下文，第一租户的身份必须不可见
    let other = seed_tenant(&admin, "rewrap-policy-b", 6807).await;
    let _other_identity = seed_identity(&admin, other).await;
    sqlx::query("SELECT set_config('app.tenant_id', $1, false)")
        .bind(other.get().to_string())
        .execute(&mut *conn)
        .await
        .expect("设置上下文失败");
    let first_visible: i64 =
        sqlx::query_scalar("SELECT count(*) FROM identities WHERE tenant_id = $1")
            .bind(tenant.get())
            .fetch_one(&mut *conn)
            .await
            .expect("查询失败");
    assert_eq!(first_visible, 0, "不得借策略读到其他租户的身份");
}
