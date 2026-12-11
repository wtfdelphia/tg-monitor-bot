//! 启动期配置校验。定义处是 docs/design/eng/01-配置与Secret.md §四，
//! 变量清单与「哪个角色需要哪些」在同文档 §二。
//!
//! 本模块只管**能在不连库时判定**的两条：§4.1（必填项与角色匹配）与
//! §4.5（`RUST_LOG` 过滤器）。要连库的 §4.2/§4.3 在 `tgm-db` 的 `preflight`
//! 里 —— 拆开的理由是本模块可以是纯函数，而纯函数的断言不需要跑容器。
//!
//! §四 的元规则：**把全部缺失项收集齐再一次性报错**。所以这里返回的是
//! `Vec<ConfigProblem>` 而不是在第一个问题上 `return Err` —— 按角色配十几个
//! 变量，逐个试错要重启十几次。

use crate::oidc::{OidcAlgorithmError, OidcSigningAlgorithm};
use crate::profile::Profile;

/// 一条配置问题。`Display` 出来的文本就是运维要读的那一行。
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigProblem {
    #[error("缺少 {0}（该角色必填，见 eng/01 §二）")]
    Missing(&'static str),

    /// §4.1 明写「多配的项也要报」。理由不是整洁：`control-plane` 上出现
    /// `TGM_LOCAL_KEK`，说明部署模板把所有变量喂给了所有角色 ——
    /// 那让 §二 的权限收敛整个失效，而系统照样启动得起来。
    #[error("多配了 {0}（该角色不需要它，配了说明部署模板没按角色收敛，见 eng/01 §4.1）")]
    Unexpected(&'static str),

    /// §4.5。production 下 `RUST_LOG` 显式给了却不含 `sqlx=warn` 时拒绝启动。
    #[error(
        "production 下 RUST_LOG 显式指定却不含 sqlx=warn（现为 {0:?}）—— \
         sqlx 把绑定参数打进日志，identity_secrets 的写入绑的是密文与 nonce，\
         见 eng/01 §4.5"
    )]
    SqlxLogNotSilenced(String),

    #[error("TGM_OIDC_ALG 的 profile 登录只接受 RS256 或 ES256，收到 {0:?}")]
    InvalidOidcAlgorithm(String),

    #[error("TGM_KEK_BACKEND 只接受 kms、openbao 或 env")]
    InvalidKekBackend,

    #[error("TGM_KEK_BACKEND=kms 时必须设置 TGM_KMS_KEY_ARN")]
    MissingKmsKeyArn,

    #[error("TGM_KEK_BACKEND=kms 时不得设置 TGM_LOCAL_KEK")]
    UnexpectedLocalKek,

    #[error("TGM_KEK_BACKEND=openbao 时必须设置 {0}")]
    MissingOpenBao(&'static str),

    #[error("TGM_OPENBAO_KEY 只允许 1–128 个 ASCII 字母、数字、下划线或连字符")]
    InvalidOpenBaoKey,

    #[error("TGM_KEK_BACKEND=openbao 时不得设置 AWS KMS 或 env 后端变量")]
    UnexpectedOpenBaoBackendVariable,

    #[error("TGM_OPENBAO_ADDR 必须是指向本机且无额外路径的 HTTPS URL")]
    InvalidOpenBaoAddress,

    #[error("TGM_OPENBAO_CACERT 必须用于 HTTPS 服务")]
    InvalidOpenBaoCaCert,

    #[error("TGM_OPENBAO_KEY_VERSION 必须是正整数")]
    InvalidOpenBaoKeyVersion,

    #[error("kek-rewrap 缺少 {0}")]
    RewrapMissing(&'static str),

    #[error("kek-rewrap 多配了 {0}")]
    RewrapUnexpected(&'static str),

    #[error("kek-rewrap 的 source 与 target 不得是同一种后端：同名环境变量无法区分两个实例")]
    RewrapSameBackend,

    #[error("kek-rewrap 的后端种类只接受 env、kms 或 openbao")]
    RewrapInvalidBackend(String),

    #[error("kek-rewrap --execute 必须提供 --approval-ref")]
    RewrapApprovalMissing,

    #[error("TGM_KEK_BACKEND=env 时必须设置 TGM_LOCAL_KEK")]
    MissingLocalKek,

    #[error("TGM_KEK_BACKEND=env 时不得设置 TGM_KMS_KEY_ARN")]
    UnexpectedKmsKeyArn,

    #[error("AWS_ACCESS_KEY_ID 与 AWS_SECRET_ACCESS_KEY 必须同时设置")]
    IncompleteAwsStaticCredentials,

    /// 默认凭据链里 Environment provider 排第一。静态 key 与别的来源并存时，
    /// 别的来源（如 Roles Anywhere 的 `credential_process`）静默不生效，
    /// 迁移看起来完成了，实际仍在用长期 key。见 PRE-003 验证记录 G/A 探针。
    #[error(
        "AWS 静态 key 不得与 {0} 并存 —— 环境变量凭据优先，另一来源会被静默忽略，见 eng/01 §二"
    )]
    AwsStaticCredentialsShadowSource(&'static str),

    /// OCI 等非 AWS 主机上 `169.254.169.254` 是该平台自己的元数据服务；
    /// 凭据链末端的 IMDS provider 不能去碰它。
    #[error("TGM_KEK_BACKEND=kms 时必须设置 AWS_EC2_METADATA_DISABLED=true（见 eng/01 §二）")]
    AwsImdsNotDisabled,

    /// 提案 KEK-selfhosted-compat §3.1：自定义 KMS endpoint 只给 local-kms 这类
    /// 非生产级模拟器用。production 下必须显式承认，否则抄错的环境文件会把
    /// 真实凭据的信封密钥交给伪造的 endpoint。
    #[error(
        "production 下设置 TGM_KMS_ENDPOINT 必须同时设置          TGM_KMS_ENDPOINT_INSECURE_ACK=local-dev-only（该 endpoint 不是生产级密钥服务）"
    )]
    KmsEndpointOverrideNotAcknowledged,

    /// `TGM_PROFILE` 缺失。它本可以走 `Missing`，但单独一条是因为它的**后果**
    /// 不同：profile 定不下来时 §4.5 那条判不了（见 `check` 里对 `None` 的处理），
    /// 所以这一条同时是「本轮有一条检查没跑」的记号。
    #[error("缺少 TGM_PROFILE（见 eng/01 §二）—— 它缺失时 §4.5 的日志过滤器检查跳过")]
    ProfileMissing,

    /// `TGM_PROFILE` 取值不认识。**不兜底成 development** ——
    /// 那会让拼错的生产部署拿到宽松档（`profile.rs` 的 `near_misses` 那条测试）。
    #[error(
        "TGM_PROFILE 只接受 production 或 development，收到 {0:?} —— \
         取值不认识时 §4.5 的日志过滤器检查跳过"
    )]
    ProfileUnknown(String),
}

/// 进程角色。取值与 `tgm serve --role` 一一对应（eng/00 §一）。
///
/// 这里再定一份而不是复用 bin 里那个 clap enum：`tgm-core` 不依赖 clap，
/// 而必填集是**配置规则**，属于领域知识，不该住在参数解析层。
/// 两份的一致性由 `bins/tgm` 那边的 `From` 转换承担（一处映射，可 grep）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    ControlPlane,
    BotGateway,
    MtprotoWorker,
    Fanout,
    Rule,
    Delivery,
}

impl Role {
    /// 持有 KEK 配置的角色。control-plane 只 wrap（ADR-0032），另外三个能 unwrap。
    pub fn uses_kek(self) -> bool {
        matches!(
            self,
            Role::ControlPlane | Role::BotGateway | Role::MtprotoWorker | Role::Delivery
        )
    }
}

/// 全部角色都必填的项（eng/01 §二 的「全部」行）。
///
/// `TGM_DB_URL_OWNER` **不在任何角色的必填集里**，而且在下面被显式禁掉 ——
/// §二 那句「常驻进程不得持有」是硬纪律：拿到它就等于可以用 owner 身份连进来，
/// spec/05 §3.3 纪律 1（应用角色非 owner）在运行时失去意义。
const COMMON: &[&str] = &[
    "TGM_PROFILE",
    "TGM_DB_URL_APP",
    "TGM_REDIS_URL",
    // RUST_LOG 不在必填里：§二 给了默认值 `info,sqlx=warn`。
    // 「显式给了却不含 sqlx=warn」是 §4.5 的事，由 check_rust_log 管。
];

/// 该角色额外必填的项。
fn extra_required(role: Role) -> &'static [&'static str] {
    match role {
        Role::ControlPlane => &[
            "TGM_DB_URL_AUTH",
            "TGM_DB_URL_OPS",
            "TGM_OIDC_BOT_ID",
            "TGM_OIDC_ALG",
            "TGM_OIDC_REDIRECT_URL",
            "TGM_OIDC_CLIENT_SECRET",
            "TGM_CONTROL_BOT_TOKEN",
            "TGM_CONTROL_BOT_SECRET_TOKEN",
            "TGM_CONTROL_BOT_IDENTITY_ID",
            "TGM_CONTROL_BOT_USERNAME",
            // ADR-0032：Bot Token 录入要 wrap 新 DEK。生产上只给 kms:Encrypt，
            // 启动期 encrypt-only 自测实测它解不开。
            "TGM_KEK_BACKEND",
            // TGM_LISTEN_ADDR 不必填：§二 给了默认 127.0.0.1:8080，
            // 且那个默认值本身是安全选择（配错时失败方向是「连不上」而非「上公网」）
        ],
        Role::BotGateway => &[
            "TGM_DB_URL_AUTH",
            "TGM_KEK_BACKEND",
            "TGM_DATA_BOT_SECRET_TOKEN",
            "TGM_DATA_BOT_IDENTITY_ID",
        ],
        // 媒体中转（WP-5-delivery-media 片 2）：S3 用独立静态凭据，不走 AWS 默认链 ——
        // 默认链给的是 KMS 的身份，两者混用会让 KMS 角色顺带拿到桶权限
        Role::MtprotoWorker => &[
            "TGM_KEK_BACKEND",
            "TGM_S3_ENDPOINT",
            "TGM_S3_BUCKET",
            "TGM_S3_ACCESS_KEY_ID",
            "TGM_S3_SECRET_ACCESS_KEY",
        ],
        // ADR-0033：平台自己的 api_id / api_hash 只用于以租户 Bot 身份 bot_sign_in。
        Role::Delivery => &[
            "TGM_KEK_BACKEND",
            "TGM_S3_ENDPOINT",
            "TGM_S3_BUCKET",
            "TGM_S3_ACCESS_KEY_ID",
            "TGM_S3_SECRET_ACCESS_KEY",
            "TGM_PLATFORM_API_ID",
            "TGM_PLATFORM_API_HASH",
        ],
        // fanout 跑媒体对象清理（WP-5-delivery-media 片 3 批准记录第 6 条），要桶的读删权限；
        // 不碰凭据，所以没有 KEK。
        Role::Fanout => &[
            "TGM_DB_URL_MEDIA_CLEANUP",
            "TGM_S3_ENDPOINT",
            "TGM_S3_BUCKET",
            "TGM_S3_ACCESS_KEY_ID",
            "TGM_S3_SECRET_ACCESS_KEY",
        ],
        // rule 只要 COMMON：不碰凭据也不碰对象存储 ——
        // 这正是 §二 那句「某个角色不需要的项，就不该配给它」想达到的形状
        Role::Rule => &[],
    }
}

/// 这个角色**允许**出现的项。不在这里面的都算多配（§4.1）。
///
/// production 下启用 `TGM_KMS_ENDPOINT` 时必须逐字匹配的确认值。
/// 字面量要出现在环境文件里，让「非生产级密钥服务」这件事看得见。
/// 见提案 KEK-selfhosted-compat §3.1。
pub const KMS_ENDPOINT_INSECURE_ACK: &str = "local-dev-only";

/// 与必填集的差集是「可选项」：`TGM_LISTEN_ADDR`（有默认值）、
/// `TGM_KMS_KEY_ARN` / `TGM_LOCAL_KEK`（取决于 `TGM_KEK_BACKEND`）、
/// 以及 `RUST_LOG` 和 AWS 那两个。
pub fn allowed(role: Role) -> Vec<&'static str> {
    let mut v: Vec<&'static str> = COMMON.to_vec();
    v.push("RUST_LOG");
    v.extend_from_slice(extra_required(role));
    match role {
        Role::ControlPlane => {
            v.push("TGM_LISTEN_ADDR");
            // G5：/metrics 私有监听。可选 —— 不设置就不暴露指标（本片不启用生产抓取）；
            // 设置则必须回环，由 bins/tgm 的值校验拦非回环。只给 control-plane：
            // 形态 A 单实例下它是唯一的平台面进程，指标不随业务角色重复暴露。
            v.push("TGM_METRICS_LISTEN_ADDR");
            v.push("TGM_DB_URL_EXECUTION");
            // QR 登录（MTProto）默认代理：无直连出口的部署上扫码须经 SOCKS5。
            // 可选项 —— 不进 COMMON/extra_required；不进 known_names()（与 HTTP_PROXY 等同例）。
            v.push("TGM_MTPROTO_PROXY_URL");
            v.extend_from_slice(&["TGM_KMS_KEY_ARN", "TGM_LOCAL_KEK"]);
        }
        Role::BotGateway => {
            v.push("TGM_BOT_GATEWAY_LISTEN_ADDR");
            v.push("TGM_DATA_BOT_TENANT_ID");
            v.extend_from_slice(&["TGM_KMS_KEY_ARN", "TGM_LOCAL_KEK"]);
            // getUpdates 轮询（PR #187）需要这两组可选变量：
            // TGM_DB_URL_EXECUTION —— 轮询经 load_bot_token 从 identity_secrets
            // 解密 Bot token，WorkerGuard 在 production 下要求直连；
            // 不开轮询时不需要，见 check() 的 Missing 判定只对
            // ControlPlane/MtprotoWorker/Delivery 要求它。
            // TGM_BOT_GATEWAY_POLLING* —— 轮询开关、超时、Bot API 地址；
            // 默认关闭，webhook 行为不变。可选项 —— 不进 COMMON/
            // extra_required；不进 known_names()（与 HTTP_PROXY 等同例）。
            v.push("TGM_DB_URL_EXECUTION");
            v.extend_from_slice(&[
                "TGM_BOT_GATEWAY_POLLING",
                "TGM_BOT_GATEWAY_POLL_TIMEOUT_SECS",
                "TGM_BOT_GATEWAY_POLL_BASE_URL",
            ]);
        }
        Role::MtprotoWorker | Role::Delivery => {
            v.push("TGM_DB_URL_EXECUTION");
            v.extend_from_slice(&["TGM_KMS_KEY_ARN", "TGM_LOCAL_KEK", "TGM_S3_REGION"]);
        }
        Role::Fanout => v.push("TGM_S3_REGION"),
        Role::Rule => {}
    }
    // 出站 HTTPS 代理（Rocky 经宿主机 HTTP 代理访问 Telegram 时用）。
    // control-plane 用 reqwest 调 Telegram HTTPS（OIDC token 换取/JWKS/
    // 控制 Bot Bot API），必须放行；bot-gateway、delivery 同为面向
    // Telegram 的角色，一并放行，部署时可统一配置出站代理。
    // mtproto-worker、fanout、rule 不调 Telegram HTTPS，不放行。
    // 可选项 —— 不进 COMMON/extra_required；不进 known_names()
    //（后者与 eng/01 §二 对齐，见 PR 说明）。
    if matches!(role, Role::ControlPlane | Role::BotGateway | Role::Delivery) {
        v.extend_from_slice(&["HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY"]);
    }
    if role.uses_kek() {
        v.extend_from_slice(&[
            "TGM_OPENBAO_ADDR",
            "TGM_OPENBAO_TOKEN",
            "TGM_OPENBAO_KEY",
            "TGM_OPENBAO_KEY_VERSION",
            "TGM_OPENBAO_CACERT",
        ]);
        v.extend_from_slice(&[
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "AWS_PROFILE",
            "AWS_CONFIG_FILE",
            "AWS_SHARED_CREDENTIALS_FILE",
            "AWS_REGION",
            "AWS_DEFAULT_REGION",
            "AWS_ROLE_ARN",
            "AWS_ROLE_SESSION_NAME",
            "AWS_WEB_IDENTITY_TOKEN_FILE",
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
            "AWS_CONTAINER_AUTHORIZATION_TOKEN",
            "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
            "AWS_EC2_METADATA_DISABLED",
            // 提案 KEK-selfhosted-compat §3.1：只对 KEK 角色有意义。
            "TGM_KMS_ENDPOINT",
            "TGM_KMS_ENDPOINT_INSECURE_ACK",
        ]);
    }
    v
}

/// 与环境变量静态 key 互斥的凭据来源变量。它们在凭据链里排在 Environment 之后，
/// 并存时永远轮不到。`AWS_SESSION_TOKEN` 属于静态 key 本身，不在此列。
///
/// 只能按变量名判定：未设 `AWS_CONFIG_FILE` 时 SDK 仍会读 `~/.aws/config`，
/// 那份文件里的 `credential_process` 这里看不见 —— eng/01 §二 要求服务账户的
/// HOME 下不放 `.aws/`。
const AWS_NON_STATIC_SOURCES: &[&str] = &[
    "AWS_PROFILE",
    "AWS_CONFIG_FILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_ROLE_ARN",
    "AWS_WEB_IDENTITY_TOKEN_FILE",
    "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
];

/// 无论什么角色都不得出现的项。
///
/// 单独列出来而不是靠 `allowed` 的补集，是因为这一条的性质不同：
/// 多配 `TGM_LOCAL_KEK` 是部署模板不收敛，而常驻进程持有 owner 连接串
/// 是一条硬纪律被破（§二 末段）。两者都报 `Unexpected`，但前者可能是疏忽，
/// 后者一定要停下来看。
const NEVER: &[&str] = &["TGM_DB_URL_OWNER"];

/// §4.1 + §4.5 的全部检查。`present` 是「这些变量存在且非空」的集合。
///
/// `raw_profile` 收的是**未解析的原始值**（`None` = 变量缺失），解析在本函数内。
/// 早先的签名要一个解析好的 `Profile`，于是调用方必须先解析、失败就早退 ——
/// 那让 `TGM_PROFILE` 缺失或拼错时只报它自己一条，同时缺的别的变量下一轮才看见，
/// 与 §四 的元规则「缺失项收齐再一次报」不同形。收进来之后 profile 出问题
/// 也只是一条 problem，别的检查照跑。
///
/// 代价写明：profile 定不下来时 §4.5 那条**判不了**（它以 `is_production()`
/// 为条件），所以那两条 problem 的文案里带了「§4.5 跳过」——
/// 一条没跑的检查不能长得像一条通过的检查。
///
/// 取 `present`/`rust_log` 作参数而不是自己读 `std::env`：与 `EnvKek::new`
/// 同一条理由 —— 读 env 的版本只能靠改进程环境来测，而 env 是进程全局的，
/// 并行测试会互相干扰，于是这条最关键的断言会变成一条偶尔跑的测试。
/// 真正读 env 的那一层在 `bins/tgm`，只有一处，可 grep。
pub fn check(
    role: Role,
    raw_profile: Option<&str>,
    present: &[&str],
    rust_log: Option<&str>,
) -> Vec<ConfigProblem> {
    let mut problems = Vec::new();

    // profile 先解析，但失败不早退 —— 收成 problem，让后面的检查照跑。
    let profile = match raw_profile {
        None => {
            problems.push(ConfigProblem::ProfileMissing);
            None
        }
        Some(raw) => match Profile::parse(raw) {
            Ok(p) => Some(p),
            Err(_) => {
                problems.push(ConfigProblem::ProfileUnknown(raw.to_string()));
                None
            }
        },
    };

    let mut required: Vec<&'static str> = COMMON.to_vec();
    required.extend_from_slice(extra_required(role));
    for name in required {
        // TGM_PROFILE 也在 COMMON 里（它确实是必填项，那张表不该为本函数的
        // 实现细节挖个洞），但它缺失时上面已经报了 ProfileMissing ——
        // 同一件事报两行会让运维以为是两个问题。
        if name == "TGM_PROFILE" {
            continue;
        }
        if !present.contains(&name) {
            problems.push(ConfigProblem::Missing(name));
        }
    }
    if matches!(
        role,
        Role::ControlPlane | Role::MtprotoWorker | Role::Delivery
    ) && raw_profile == Some("production")
        && !present.contains(&"TGM_DB_URL_EXECUTION")
    {
        problems.push(ConfigProblem::Missing("TGM_DB_URL_EXECUTION"));
    }

    let ok = allowed(role);
    for name in NEVER {
        if present.contains(name) {
            problems.push(ConfigProblem::Unexpected(name));
        }
    }
    // 多配的判定只对**已知**变量名生效。未知名字一律放过 ——
    // 进程环境里本来就有 PATH、HOME、LANG 一堆东西，按「不在白名单就报」
    // 会让这条检查在任何真实环境里都报几十条，那等于没有这条检查。
    for name in known_names() {
        if present.contains(name) && !ok.contains(name) && !NEVER.contains(name) {
            problems.push(ConfigProblem::Unexpected(name));
        }
    }

    if role.uses_kek()
        && present.contains(&"AWS_ACCESS_KEY_ID") != present.contains(&"AWS_SECRET_ACCESS_KEY")
    {
        problems.push(ConfigProblem::IncompleteAwsStaticCredentials);
    }

    if present.contains(&"AWS_ACCESS_KEY_ID") || present.contains(&"AWS_SECRET_ACCESS_KEY") {
        for source in AWS_NON_STATIC_SOURCES {
            if present.contains(source) {
                problems.push(ConfigProblem::AwsStaticCredentialsShadowSource(source));
            }
        }
    }

    // profile 是 None 时这一条判不了，跳过。跳过这件事本身已经在
    // ProfileMissing / ProfileUnknown 的文案里说了 —— 否则 profile 拼错的
    // production 部署会看到一份「RUST_LOG 没报错」的输出，而那条根本没跑。
    if let Some(filter) = rust_log
        && profile.is_some_and(Profile::is_production)
        && !filter.contains("sqlx=warn")
    {
        problems.push(ConfigProblem::SqlxLogNotSilenced(filter.to_string()));
    }

    problems
}

pub fn check_kek_backend(
    role: Role,
    backend: Option<&str>,
    kms_key_arn: Option<&str>,
    local_kek: Option<&str>,
    imds_disabled: Option<&str>,
    kms_endpoint: Option<&str>,
    kms_endpoint_ack: Option<&str>,
    raw_profile: Option<&str>,
) -> Vec<ConfigProblem> {
    if !role.uses_kek() {
        return Vec::new();
    }

    match backend {
        Some("kms") => {
            let mut problems = Vec::new();
            if kms_key_arn.is_none_or(str::is_empty) {
                problems.push(ConfigProblem::MissingKmsKeyArn);
            }
            if local_kek.is_some_and(|value| !value.is_empty()) {
                problems.push(ConfigProblem::UnexpectedLocalKek);
            }
            if !imds_disabled.is_some_and(|value| value.eq_ignore_ascii_case("true")) {
                problems.push(ConfigProblem::AwsImdsNotDisabled);
            }
            // 空值等于没设：只有真正指向某个地址时才要求确认。
            if kms_endpoint.is_some_and(|value| !value.is_empty())
                && raw_profile == Some("production")
                && kms_endpoint_ack != Some(KMS_ENDPOINT_INSECURE_ACK)
            {
                problems.push(ConfigProblem::KmsEndpointOverrideNotAcknowledged);
            }
            problems
        }
        Some("env") => {
            let mut problems = Vec::new();
            if local_kek.is_none_or(str::is_empty) {
                problems.push(ConfigProblem::MissingLocalKek);
            }
            if kms_key_arn.is_some_and(|value| !value.is_empty()) {
                problems.push(ConfigProblem::UnexpectedKmsKeyArn);
            }
            problems
        }
        Some("openbao") => Vec::new(),
        Some(_) => vec![ConfigProblem::InvalidKekBackend],
        None => Vec::new(),
    }
}

/// OpenBao KEK 后端相关的环境变量集合，从运行环境或环境文件收集后
/// 一次性交给检查函数；收成结构体是为了避免长参数列表，检查逻辑不变。
pub struct OpenBaoBackendEnv<'a> {
    pub backend: Option<&'a str>,
    pub addr: Option<&'a str>,
    pub token: Option<&'a str>,
    pub key: Option<&'a str>,
    pub key_version: Option<&'a str>,
    pub cacert: Option<&'a str>,
    pub kms_key_arn: Option<&'a str>,
    pub local_kek: Option<&'a str>,
    pub kms_endpoint: Option<&'a str>,
    pub kms_ack: Option<&'a str>,
    pub imds_disabled: Option<&'a str>,
    pub present: &'a [&'a str],
}

pub fn check_openbao_backend(role: Role, env: &OpenBaoBackendEnv<'_>) -> Vec<ConfigProblem> {
    if !role.uses_kek() {
        return Vec::new();
    }
    let OpenBaoBackendEnv {
        backend,
        addr,
        token,
        key,
        key_version,
        cacert,
        kms_key_arn,
        local_kek,
        kms_endpoint,
        kms_ack,
        imds_disabled,
        present,
    } = *env;
    let has_openbao_variable = [addr, token, key, key_version, cacert]
        .into_iter()
        .flatten()
        .any(|value| !value.is_empty());
    if backend != Some("openbao") {
        return if has_openbao_variable {
            vec![ConfigProblem::UnexpectedOpenBaoBackendVariable]
        } else {
            Vec::new()
        };
    }
    let mut problems = Vec::new();
    for (name, value) in [
        ("TGM_OPENBAO_ADDR", addr),
        ("TGM_OPENBAO_TOKEN", token),
        ("TGM_OPENBAO_KEY", key),
        ("TGM_OPENBAO_KEY_VERSION", key_version),
    ] {
        if value.is_none_or(str::is_empty) {
            problems.push(ConfigProblem::MissingOpenBao(name));
        }
    }
    if key.is_some_and(|value| !valid_openbao_key(value)) {
        problems.push(ConfigProblem::InvalidOpenBaoKey);
    }
    if key_version.is_some_and(|value| !value.parse::<u32>().is_ok_and(|version| version > 0)) {
        problems.push(ConfigProblem::InvalidOpenBaoKeyVersion);
    }
    let aws_kms_variable_present = present.iter().any(|name| {
        matches!(
            *name,
            "AWS_ACCESS_KEY_ID"
                | "AWS_SECRET_ACCESS_KEY"
                | "AWS_SESSION_TOKEN"
                | "AWS_PROFILE"
                | "AWS_CONFIG_FILE"
                | "AWS_SHARED_CREDENTIALS_FILE"
                | "AWS_REGION"
                | "AWS_DEFAULT_REGION"
                | "AWS_ROLE_ARN"
                | "AWS_ROLE_SESSION_NAME"
                | "AWS_WEB_IDENTITY_TOKEN_FILE"
                | "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI"
                | "AWS_CONTAINER_CREDENTIALS_FULL_URI"
                | "AWS_CONTAINER_AUTHORIZATION_TOKEN"
                | "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE"
                | "AWS_EC2_METADATA_DISABLED"
                | "AWS_ENDPOINT_URL"
                | "AWS_ENDPOINT_URL_STS"
                | "AWS_ENDPOINT_URL_KMS"
                | "AWS_EC2_METADATA_SERVICE_ENDPOINT"
                | "AWS_EC2_METADATA_SERVICE_ENDPOINT_MODE"
        )
    });
    if aws_kms_variable_present
        || kms_key_arn.is_some_and(|value| !value.is_empty())
        || local_kek.is_some_and(|value| !value.is_empty())
        || kms_endpoint.is_some_and(|value| !value.is_empty())
        || kms_ack.is_some_and(|value| !value.is_empty())
        || imds_disabled.is_some_and(|value| !value.is_empty())
    {
        problems.push(ConfigProblem::UnexpectedOpenBaoBackendVariable);
    }
    if let Some(address) = addr.filter(|value| !value.is_empty()) {
        let valid = url::Url::parse(address).is_ok_and(|url| {
            let loopback = match url.host() {
                Some(url::Host::Ipv4(address)) => address.is_loopback(),
                Some(url::Host::Ipv6(address)) => address.is_loopback(),
                Some(url::Host::Domain(_)) | None => false,
            };
            url.scheme() == "https"
                && loopback
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
        });
        if !valid {
            problems.push(ConfigProblem::InvalidOpenBaoAddress);
        }
    }
    if cacert.is_some_and(|value| !value.is_empty() && !std::path::Path::new(value).is_absolute()) {
        problems.push(ConfigProblem::InvalidOpenBaoCaCert);
    }
    problems
}

fn valid_openbao_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub fn check_auth_cleanup(
    raw_profile: Option<&str>,
    present: &[&str],
    rust_log: Option<&str>,
) -> Vec<ConfigProblem> {
    check_cleanup(raw_profile, present, rust_log, "TGM_DB_URL_AUTH_CLEANUP")
}

pub fn check_tenant_cleanup(
    raw_profile: Option<&str>,
    present: &[&str],
    rust_log: Option<&str>,
) -> Vec<ConfigProblem> {
    check_cleanup(raw_profile, present, rust_log, "TGM_DB_URL_TENANT_CLEANUP")
}

pub fn check_shared_cleanup(
    raw_profile: Option<&str>,
    present: &[&str],
    rust_log: Option<&str>,
) -> Vec<ConfigProblem> {
    check_cleanup(raw_profile, present, rust_log, "TGM_DB_URL_SHARED_CLEANUP")
}

pub fn check_platform_cleanup(
    raw_profile: Option<&str>,
    present: &[&str],
    rust_log: Option<&str>,
) -> Vec<ConfigProblem> {
    check_cleanup(
        raw_profile,
        present,
        rust_log,
        "TGM_DB_URL_PLATFORM_CLEANUP",
    )
}

pub fn check_tenant_lifecycle(
    raw_profile: Option<&str>,
    present: &[&str],
    rust_log: Option<&str>,
) -> Vec<ConfigProblem> {
    check_cleanup(
        raw_profile,
        present,
        rust_log,
        "TGM_DB_URL_TENANT_LIFECYCLE",
    )
}

pub fn check_tenant_purge(
    raw_profile: Option<&str>,
    present: &[&str],
    rust_log: Option<&str>,
) -> Vec<ConfigProblem> {
    check_cleanup(raw_profile, present, rust_log, "TGM_DB_URL_TENANT_PURGE")
}

/// G4 指纹重算扫描的环境边界（提案
/// `docs/plan/proposals/G4-production-fingerprint-readonly-access.md` §三）。
/// 裁剪需要两条连接（源 = 已批准恢复副本、目标 = 空裁剪副本），
/// 扫描与销毁只需要目标一条。三种动作都拒绝混入其他已登记凭据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum G4ScanAction {
    Trim,
    Scan,
    Destroy,
}

pub fn check_g4_fingerprint_scan(
    raw_profile: Option<&str>,
    present: &[&str],
    rust_log: Option<&str>,
    action: G4ScanAction,
) -> Vec<ConfigProblem> {
    let mut problems = Vec::new();
    let profile = match raw_profile {
        None => {
            problems.push(ConfigProblem::ProfileMissing);
            None
        }
        Some(raw) => match Profile::parse(raw) {
            Ok(profile) => Some(profile),
            Err(_) => {
                problems.push(ConfigProblem::ProfileUnknown(raw.to_owned()));
                None
            }
        },
    };
    let allowed: &[&'static str] = match action {
        G4ScanAction::Trim => &["TGM_DB_URL_G4_SCAN_SOURCE", "TGM_DB_URL_G4_SCAN_DEST"],
        G4ScanAction::Scan | G4ScanAction::Destroy => &["TGM_DB_URL_G4_SCAN_DEST"],
    };
    for name in allowed {
        if !present.contains(name) {
            problems.push(ConfigProblem::Missing(name));
        }
    }
    for name in known_names() {
        if present.contains(name)
            && !allowed.contains(name)
            && !["TGM_PROFILE", "RUST_LOG"].contains(name)
        {
            problems.push(ConfigProblem::Unexpected(name));
        }
    }
    if present.contains(&"DATABASE_URL") {
        problems.push(ConfigProblem::Unexpected("DATABASE_URL"));
    }
    if profile.is_some_and(Profile::is_production)
        && let Some(filter) = rust_log
        && !filter.contains("sqlx=warn")
    {
        problems.push(ConfigProblem::SqlxLogNotSilenced(filter.to_owned()));
    }
    problems
}

/// KEK 重包命令的环境边界（提案 KEK-rewrap-tool §3.3）。
/// 与清理命令同形：profile + 本命令连接串 + 两个后端的变量族，其余已登记
/// 变量一律拒绝混入。source 与 target 必须是不同种类的后端 —— 同一种类
/// 的实例共用同一族环境变量，无法在一个进程里区分两个实例。
/// KEK 重包命令的环境集合，收成结构体避免长参数列表（同 `OpenBaoBackendEnv`）。
pub struct KekRewrapEnv<'a> {
    pub source_backend: &'a str,
    pub target_backend: &'a str,
    pub execute: bool,
    pub approval_ref: Option<&'a str>,
    pub imds_disabled: Option<&'a str>,
    pub kms_ack: Option<&'a str>,
}

pub fn check_kek_rewrap(
    raw_profile: Option<&str>,
    present: &[&str],
    rust_log: Option<&str>,
    env: &KekRewrapEnv<'_>,
) -> Vec<ConfigProblem> {
    let KekRewrapEnv {
        source_backend,
        target_backend,
        execute,
        approval_ref,
        imds_disabled,
        kms_ack,
    } = *env;
    let mut problems = Vec::new();
    let profile = match raw_profile {
        None => {
            problems.push(ConfigProblem::ProfileMissing);
            None
        }
        Some(raw) => match Profile::parse(raw) {
            Ok(profile) => Some(profile),
            Err(_) => {
                problems.push(ConfigProblem::ProfileUnknown(raw.to_owned()));
                None
            }
        },
    };
    if !present.contains(&"TGM_DB_URL_KEK_REWRAP") {
        problems.push(ConfigProblem::Missing("TGM_DB_URL_KEK_REWRAP"));
    }
    let source_family = match rewrap_backend_family(source_backend) {
        Some(family) => family,
        None => {
            problems.push(ConfigProblem::RewrapInvalidBackend(
                source_backend.to_owned(),
            ));
            &[]
        }
    };
    let target_family = match rewrap_backend_family(target_backend) {
        Some(family) => family,
        None => {
            problems.push(ConfigProblem::RewrapInvalidBackend(
                target_backend.to_owned(),
            ));
            &[]
        }
    };
    if source_backend == target_backend && rewrap_backend_family(source_backend).is_some() {
        problems.push(ConfigProblem::RewrapSameBackend);
    }
    for name in source_family.iter().chain(target_family.iter()) {
        if !present.contains(name) {
            problems.push(ConfigProblem::RewrapMissing(name));
        }
    }
    // 可选项按涉及的后端种类放行：kms 的 endpoint 覆盖族、openbao 的 CACERT。
    // 不涉及的后端，其可选项混进来同样按多配处理。
    let involves_kms = source_backend == "kms" || target_backend == "kms";
    let involves_openbao = source_backend == "openbao" || target_backend == "openbao";
    for name in known_names() {
        if !present.contains(name)
            || source_family.contains(name)
            || target_family.contains(name)
            || ["TGM_PROFILE", "TGM_DB_URL_KEK_REWRAP", "RUST_LOG"].contains(name)
        {
            continue;
        }
        let allowed = matches!(
            *name,
            "TGM_KMS_ENDPOINT" | "TGM_KMS_ENDPOINT_INSECURE_ACK" | "AWS_EC2_METADATA_DISABLED"
        ) && involves_kms
            || *name == "TGM_OPENBAO_CACERT" && involves_openbao;
        if !allowed {
            problems.push(ConfigProblem::RewrapUnexpected(name));
        }
    }
    if present.contains(&"DATABASE_URL") {
        problems.push(ConfigProblem::RewrapUnexpected("DATABASE_URL"));
    }
    // kms 后端沿用 serve 侧的两道护栏：IMDS 禁用与生产 endpoint 覆盖确认。
    // 值校验与 check_kek_backend 同口径，值由调用方收集后传入（不在本函数读
    // env，保持纯函数可测）。
    let involves_kms_guard = source_backend == "kms" || target_backend == "kms";
    if involves_kms_guard {
        if !imds_disabled.is_some_and(|value| value.eq_ignore_ascii_case("true")) {
            problems.push(ConfigProblem::AwsImdsNotDisabled);
        }
        let endpoint_set = present.contains(&"TGM_KMS_ENDPOINT");
        if endpoint_set
            && profile.is_some_and(Profile::is_production)
            && kms_ack != Some(KMS_ENDPOINT_INSECURE_ACK)
        {
            problems.push(ConfigProblem::KmsEndpointOverrideNotAcknowledged);
        }
    }
    if execute && approval_ref.is_none_or(str::is_empty) {
        problems.push(ConfigProblem::RewrapApprovalMissing);
    }
    if profile.is_some_and(Profile::is_production)
        && let Some(filter) = rust_log
        && !filter.contains("sqlx=warn")
    {
        problems.push(ConfigProblem::SqlxLogNotSilenced(filter.to_owned()));
    }
    problems
}

/// 各后端必填变量族。可选项（endpoint 覆盖、CACERT）由调用侧的
/// `allowed_extra` 放行，必填项缺失在命令连库之前就报出来。
fn rewrap_backend_family(backend: &str) -> Option<&'static [&'static str]> {
    match backend {
        "env" => Some(&["TGM_LOCAL_KEK"]),
        "kms" => Some(&["TGM_KMS_KEY_ARN"]),
        "openbao" => Some(&[
            "TGM_OPENBAO_ADDR",
            "TGM_OPENBAO_TOKEN",
            "TGM_OPENBAO_KEY",
            "TGM_OPENBAO_KEY_VERSION",
        ]),
        _ => None,
    }
}

fn check_cleanup(
    raw_profile: Option<&str>,
    present: &[&str],
    rust_log: Option<&str>,
    database: &'static str,
) -> Vec<ConfigProblem> {
    let mut problems = Vec::new();
    let profile = match raw_profile {
        None => {
            problems.push(ConfigProblem::ProfileMissing);
            None
        }
        Some(raw) => match Profile::parse(raw) {
            Ok(profile) => Some(profile),
            Err(_) => {
                problems.push(ConfigProblem::ProfileUnknown(raw.to_owned()));
                None
            }
        },
    };
    if !present.contains(&database) {
        problems.push(ConfigProblem::Missing(database));
    }
    for name in known_names() {
        if present.contains(name) && !["TGM_PROFILE", database, "RUST_LOG"].contains(name) {
            problems.push(ConfigProblem::Unexpected(name));
        }
    }
    if present.contains(&"DATABASE_URL") {
        problems.push(ConfigProblem::Unexpected("DATABASE_URL"));
    }
    if profile.is_some_and(Profile::is_production)
        && let Some(filter) = rust_log
        && !filter.contains("sqlx=warn")
    {
        problems.push(ConfigProblem::SqlxLogNotSilenced(filter.to_owned()));
    }
    problems
}

/// 校验控制面 OIDC 的固定验签算法。
///
/// 算法来自部署配置，而不是来自未经验证的 `id_token` header；`none`、`HS256`
/// 等值在这里直接拒绝，避免把错误配置带进运行态验签路径。
pub fn validate_oidc_alg(value: &str) -> Result<OidcSigningAlgorithm, ConfigProblem> {
    OidcSigningAlgorithm::parse(value).map_err(|error| match error {
        OidcAlgorithmError::Unsupported | OidcAlgorithmError::Mismatch => {
            ConfigProblem::InvalidOidcAlgorithm(value.to_owned())
        }
    })
}

/// eng/01 §二 那张表里的全部变量名，加上 `NEVER` 里的。
///
/// 这份清单是「多配」判定的定义域。表里加了新变量而这里漏了，后果是
/// **那个变量的多配永远不会被报** —— 一处静默的覆盖缺口。
/// 没有机器化的办法把它和文档表格绑住（同 eng/03 §八 末条），所以它在这里，
/// 紧挨着上面那个 `allowed`，改一处时另一处在同屏。
fn known_names() -> &'static [&'static str] {
    &[
        "TGM_PROFILE",
        "RUST_LOG",
        "TGM_DB_URL_APP",
        "TGM_DB_URL_AUTH",
        "TGM_DB_URL_OPS",
        "TGM_DB_URL_OWNER",
        "TGM_DB_URL_AUTH_CLEANUP",
        "TGM_DB_URL_TENANT_CLEANUP",
        "TGM_DB_URL_SHARED_CLEANUP",
        "TGM_DB_URL_MEDIA_CLEANUP",
        "TGM_DB_URL_PLATFORM_CLEANUP",
        "TGM_DB_URL_TENANT_LIFECYCLE",
        "TGM_DB_URL_TENANT_PURGE",
        "TGM_DB_URL_EXECUTION",
        "TGM_REDIS_URL",
        "TGM_S3_ENDPOINT",
        "TGM_S3_BUCKET",
        "TGM_S3_ACCESS_KEY_ID",
        "TGM_S3_SECRET_ACCESS_KEY",
        "TGM_S3_REGION",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "AWS_PROFILE",
        "AWS_CONFIG_FILE",
        "AWS_SHARED_CREDENTIALS_FILE",
        "AWS_REGION",
        "AWS_DEFAULT_REGION",
        "AWS_ROLE_ARN",
        "AWS_ROLE_SESSION_NAME",
        "AWS_WEB_IDENTITY_TOKEN_FILE",
        "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
        "AWS_CONTAINER_CREDENTIALS_FULL_URI",
        "AWS_CONTAINER_AUTHORIZATION_TOKEN",
        "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
        "AWS_EC2_METADATA_DISABLED",
        "AWS_ENDPOINT_URL",
        "AWS_ENDPOINT_URL_STS",
        "AWS_ENDPOINT_URL_KMS",
        "AWS_EC2_METADATA_SERVICE_ENDPOINT",
        "AWS_EC2_METADATA_SERVICE_ENDPOINT_MODE",
        "TGM_KEK_BACKEND",
        "TGM_KMS_KEY_ARN",
        "TGM_KMS_ENDPOINT",
        "TGM_KMS_ENDPOINT_INSECURE_ACK",
        "TGM_LOCAL_KEK",
        "TGM_OPENBAO_ADDR",
        "TGM_OPENBAO_TOKEN",
        "TGM_OPENBAO_KEY",
        "TGM_OPENBAO_KEY_VERSION",
        "TGM_OPENBAO_CACERT",
        "TGM_OIDC_BOT_ID",
        "TGM_OIDC_ALG",
        "TGM_OIDC_REDIRECT_URL",
        "TGM_OIDC_CLIENT_SECRET",
        "TGM_CONTROL_BOT_TOKEN",
        "TGM_CONTROL_BOT_SECRET_TOKEN",
        "TGM_CONTROL_BOT_IDENTITY_ID",
        "TGM_CONTROL_BOT_USERNAME",
        "TGM_LISTEN_ADDR",
        "TGM_METRICS_LISTEN_ADDR",
        "TGM_DATA_BOT_SECRET_TOKEN",
        "TGM_DATA_BOT_IDENTITY_ID",
        "TGM_DATA_BOT_TENANT_ID",
        "TGM_BOT_GATEWAY_LISTEN_ADDR",
        "TGM_PLATFORM_API_ID",
        "TGM_PLATFORM_API_HASH",
        "TGM_DB_URL_G4_SCAN_SOURCE",
        "TGM_DB_URL_G4_SCAN_DEST",
        "TGM_DB_URL_KEK_REWRAP",
    ]
}

#[cfg(test)]
// 同 kek.rs：测试里的 expect/unwrap 就是断言本身。
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {

    #[test]
    fn kek_rewrap_configuration_is_an_independent_credential_boundary() {
        let present: Vec<&str> = vec![
            "TGM_PROFILE",
            "TGM_DB_URL_KEK_REWRAP",
            "TGM_LOCAL_KEK",
            "TGM_OPENBAO_ADDR",
            "TGM_OPENBAO_TOKEN",
            "TGM_OPENBAO_KEY",
            "TGM_OPENBAO_KEY_VERSION",
        ];
        let env = KekRewrapEnv {
            source_backend: "env",
            target_backend: "openbao",
            execute: false,
            approval_ref: None,
            imds_disabled: None,
            kms_ack: None,
        };
        assert!(check_kek_rewrap(Some("production"), &present, None, &env).is_empty());
        // execute 缺批准记录必须报
        let problems = check_kek_rewrap(
            Some("production"),
            &present,
            None,
            &KekRewrapEnv {
                execute: true,
                approval_ref: None,
                ..env
            },
        );
        assert!(problems.contains(&ConfigProblem::RewrapApprovalMissing));
        assert!(
            check_kek_rewrap(
                Some("production"),
                &present,
                None,
                &KekRewrapEnv {
                    execute: true,
                    approval_ref: Some("APPROVAL-001"),
                    ..env
                }
            )
            .is_empty()
        );
    }

    #[test]
    fn kek_rewrap_rejects_mixed_credentials_and_same_backend() {
        let mut present: Vec<&str> = vec![
            "TGM_PROFILE",
            "TGM_DB_URL_KEK_REWRAP",
            "TGM_LOCAL_KEK",
            "TGM_OPENBAO_ADDR",
            "TGM_OPENBAO_TOKEN",
            "TGM_OPENBAO_KEY",
            "TGM_OPENBAO_KEY_VERSION",
            "TGM_DB_URL_APP",
        ];
        let base = KekRewrapEnv {
            source_backend: "env",
            target_backend: "openbao",
            execute: false,
            approval_ref: None,
            imds_disabled: None,
            kms_ack: None,
        };
        let problems = check_kek_rewrap(Some("development"), &present, None, &base);
        assert!(problems.contains(&ConfigProblem::RewrapUnexpected("TGM_DB_URL_APP")));

        // 同种类后端共用环境变量族，无法区分两个实例
        let problems = check_kek_rewrap(
            Some("development"),
            &present,
            None,
            &KekRewrapEnv {
                target_backend: "env",
                ..base
            },
        );
        assert!(problems.contains(&ConfigProblem::RewrapSameBackend));

        // 缺目标后端的必填变量族
        let minimal: Vec<&str> = vec!["TGM_PROFILE", "TGM_DB_URL_KEK_REWRAP", "TGM_LOCAL_KEK"];
        let problems = check_kek_rewrap(Some("development"), &minimal, None, &base);
        assert!(problems.contains(&ConfigProblem::RewrapMissing("TGM_OPENBAO_ADDR")));

        // 未知后端种类
        let problems = check_kek_rewrap(
            Some("development"),
            &present,
            None,
            &KekRewrapEnv {
                target_backend: "hsm",
                ..base
            },
        );
        assert!(problems.contains(&ConfigProblem::RewrapInvalidBackend("hsm".to_owned())));

        // kms 可选覆盖族：涉及 kms 时 endpoint 变量不算多配；缺 IMDS 禁用要报。
        // 换后端组合前先移除 env 变量族与多配的变量，避免它们被正确地判为多配
        present.retain(|name| *name != "TGM_LOCAL_KEK" && *name != "TGM_DB_URL_APP");
        present.push("TGM_KMS_KEY_ARN");
        present.push("TGM_KMS_ENDPOINT");
        present.push("AWS_EC2_METADATA_DISABLED");
        present.push("TGM_KMS_ENDPOINT_INSECURE_ACK");
        let problems = check_kek_rewrap(
            Some("production"),
            &present,
            None,
            &KekRewrapEnv {
                source_backend: "kms",
                imds_disabled: Some("true"),
                kms_ack: Some(KMS_ENDPOINT_INSECURE_ACK),
                ..base
            },
        );
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn kek_rewrap_rejects_missing_profile_and_database() {
        let present: Vec<&str> = vec!["TGM_LOCAL_KEK"];
        let problems = check_kek_rewrap(
            None,
            &present,
            None,
            &KekRewrapEnv {
                source_backend: "env",
                target_backend: "openbao",
                execute: false,
                approval_ref: None,
                imds_disabled: None,
                kms_ack: None,
            },
        );
        assert!(problems.contains(&ConfigProblem::ProfileMissing));
        assert!(problems.contains(&ConfigProblem::Missing("TGM_DB_URL_KEK_REWRAP")));
    }

    #[test]
    fn g4_scan_configuration_is_an_independent_credential_boundary() {
        let trim_present = [
            "TGM_PROFILE",
            "TGM_DB_URL_G4_SCAN_SOURCE",
            "TGM_DB_URL_G4_SCAN_DEST",
        ];
        assert!(
            check_g4_fingerprint_scan(Some("production"), &trim_present, None, G4ScanAction::Trim)
                .is_empty()
        );
        let scan_present = ["TGM_PROFILE", "TGM_DB_URL_G4_SCAN_DEST"];
        assert!(
            check_g4_fingerprint_scan(Some("production"), &scan_present, None, G4ScanAction::Scan)
                .is_empty()
        );
        // 扫描动作多配源连接也要报：扫描只能看裁剪副本。
        assert!(
            check_g4_fingerprint_scan(Some("production"), &trim_present, None, G4ScanAction::Scan)
                .contains(&ConfigProblem::Unexpected("TGM_DB_URL_G4_SCAN_SOURCE"))
        );
        // 混入任何其他已登记凭据都报。
        for forbidden in known_names().iter().copied().chain(["DATABASE_URL"]) {
            if ["TGM_PROFILE", "RUST_LOG"].contains(&forbidden) {
                continue;
            }
            let mut mixed = vec!["TGM_PROFILE"];
            if !forbidden.starts_with("TGM_DB_URL_G4_SCAN") {
                mixed.push(forbidden);
                let mut found = false;
                for action in [
                    G4ScanAction::Trim,
                    G4ScanAction::Scan,
                    G4ScanAction::Destroy,
                ] {
                    let mut env = mixed.clone();
                    env.push("TGM_DB_URL_G4_SCAN_SOURCE");
                    env.push("TGM_DB_URL_G4_SCAN_DEST");
                    if check_g4_fingerprint_scan(Some("production"), &env, None, action)
                        .contains(&ConfigProblem::Unexpected(forbidden))
                    {
                        found = true;
                        break;
                    }
                }
                assert!(found, "混入 {forbidden} 未被报出");
            }
        }
        assert!(
            check_g4_fingerprint_scan(None, &[], None, G4ScanAction::Trim)
                .contains(&ConfigProblem::ProfileMissing)
        );
        assert!(
            check_g4_fingerprint_scan(
                Some("production"),
                &["TGM_PROFILE"],
                None,
                G4ScanAction::Trim
            )
            .contains(&ConfigProblem::Missing("TGM_DB_URL_G4_SCAN_SOURCE"))
        );
        assert!(
            check_g4_fingerprint_scan(
                Some("production"),
                &scan_present,
                Some("debug"),
                G4ScanAction::Scan
            )
            .iter()
            .any(|problem| matches!(problem, ConfigProblem::SqlxLogNotSilenced(_)))
        );
        // 常驻角色环境里出现扫描连接串要报多配。
        assert!(
            check(
                Role::Rule,
                Some("production"),
                &["TGM_PROFILE", "TGM_DB_URL_G4_SCAN_DEST"],
                None
            )
            .contains(&ConfigProblem::Unexpected("TGM_DB_URL_G4_SCAN_DEST"))
        );
    }

    #[test]
    fn tenant_lifecycle_has_no_other_credentials() {
        let present = ["TGM_PROFILE", "TGM_DB_URL_TENANT_LIFECYCLE"];
        assert!(super::check_tenant_lifecycle(Some("development"), &present, None).is_empty());
        for name in super::known_names().iter().copied().chain(["DATABASE_URL"]) {
            if ["TGM_PROFILE", "TGM_DB_URL_TENANT_LIFECYCLE", "RUST_LOG"].contains(&name) {
                continue;
            }
            assert!(
                super::check_tenant_lifecycle(
                    Some("development"),
                    &[present[0], present[1], name],
                    None
                )
                .contains(&super::ConfigProblem::Unexpected(name))
            );
        }
        for role in [
            super::Role::ControlPlane,
            super::Role::BotGateway,
            super::Role::MtprotoWorker,
            super::Role::Fanout,
            super::Role::Rule,
            super::Role::Delivery,
        ] {
            let mut names = minimal(role);
            names.push("TGM_DB_URL_TENANT_LIFECYCLE");
            assert!(
                super::check(role, Some("development"), &names, None).contains(
                    &super::ConfigProblem::Unexpected("TGM_DB_URL_TENANT_LIFECYCLE")
                )
            );
        }
    }
    use super::{
        COMMON, ConfigProblem, G4ScanAction, KMS_ENDPOINT_INSECURE_ACK, KekRewrapEnv,
        OpenBaoBackendEnv, Role, check, check_auth_cleanup, check_g4_fingerprint_scan,
        check_kek_backend, check_kek_rewrap, check_openbao_backend, check_platform_cleanup,
        check_shared_cleanup, check_tenant_cleanup, check_tenant_purge, extra_required,
        known_names, validate_oidc_alg,
    };
    use crate::oidc::OidcSigningAlgorithm;

    #[test]
    fn auth_cleanup_configuration_is_an_independent_credential_boundary() {
        let present = ["TGM_PROFILE", "TGM_DB_URL_AUTH_CLEANUP"];
        assert!(check_auth_cleanup(Some("production"), &present, None).is_empty());
        for forbidden in known_names().iter().copied().chain(["DATABASE_URL"]) {
            if ["TGM_PROFILE", "TGM_DB_URL_AUTH_CLEANUP", "RUST_LOG"].contains(&forbidden) {
                continue;
            }
            let mut mixed = present.to_vec();
            mixed.push(forbidden);
            assert!(
                check_auth_cleanup(Some("production"), &mixed, None)
                    .contains(&ConfigProblem::Unexpected(forbidden))
            );
        }
        assert!(check_auth_cleanup(None, &[], None).contains(&ConfigProblem::ProfileMissing));
        assert!(
            check_auth_cleanup(Some("prod"), &present, None)
                .iter()
                .any(|problem| matches!(problem, ConfigProblem::ProfileUnknown(_)))
        );
        assert!(
            check_auth_cleanup(Some("production"), &[], Some("debug"))
                .contains(&ConfigProblem::Missing("TGM_DB_URL_AUTH_CLEANUP"))
        );
        assert!(
            check_auth_cleanup(Some("production"), &present, Some("debug"))
                .iter()
                .any(|problem| matches!(problem, ConfigProblem::SqlxLogNotSilenced(_)))
        );
        assert!(
            check(
                Role::Rule,
                Some("production"),
                &["TGM_PROFILE", "TGM_DB_URL_AUTH_CLEANUP"],
                None
            )
            .contains(&ConfigProblem::Unexpected("TGM_DB_URL_AUTH_CLEANUP"))
        );
    }

    #[test]
    fn tenant_cleanup_configuration_rejects_every_other_credential() {
        let present = ["TGM_PROFILE", "TGM_DB_URL_TENANT_CLEANUP"];
        assert!(super::check_tenant_cleanup(Some("production"), &present, None).is_empty());
        for forbidden in known_names().iter().copied().chain(["DATABASE_URL"]) {
            if ["TGM_PROFILE", "TGM_DB_URL_TENANT_CLEANUP", "RUST_LOG"].contains(&forbidden) {
                continue;
            }
            let mut mixed = present.to_vec();
            mixed.push(forbidden);
            assert!(
                super::check_tenant_cleanup(Some("production"), &mixed, None)
                    .contains(&ConfigProblem::Unexpected(forbidden))
            );
        }
        assert!(
            super::check_tenant_cleanup(None, &[], None).contains(&ConfigProblem::ProfileMissing)
        );
        assert!(
            super::check_tenant_cleanup(Some("unknown"), &present, None)
                .iter()
                .any(|problem| matches!(problem, ConfigProblem::ProfileUnknown(_)))
        );
        assert!(
            super::check_tenant_cleanup(Some("production"), &[], Some("debug"))
                .contains(&ConfigProblem::Missing("TGM_DB_URL_TENANT_CLEANUP"))
        );
        assert!(
            super::check_tenant_cleanup(Some("production"), &present, Some("debug"))
                .iter()
                .any(|problem| matches!(problem, ConfigProblem::SqlxLogNotSilenced(_)))
        );
        assert!(
            check(Role::Rule, Some("production"), &present, None)
                .contains(&ConfigProblem::Unexpected("TGM_DB_URL_TENANT_CLEANUP"))
        );
    }

    #[test]
    fn tenant_purge_configuration_is_an_independent_credential_boundary() {
        let present = ["TGM_PROFILE", "TGM_DB_URL_TENANT_PURGE"];
        assert!(check_tenant_purge(Some("production"), &present, None).is_empty());
        for forbidden in known_names().iter().copied().chain(["DATABASE_URL"]) {
            if ["TGM_PROFILE", "TGM_DB_URL_TENANT_PURGE", "RUST_LOG"].contains(&forbidden) {
                continue;
            }
            let mut mixed = present.to_vec();
            mixed.push(forbidden);
            assert!(
                check_tenant_purge(Some("production"), &mixed, None)
                    .contains(&ConfigProblem::Unexpected(forbidden)),
                "不应把 {forbidden} 带入物理清理环境"
            );
        }
        assert!(
            check_tenant_purge(Some("production"), &[], None)
                .contains(&ConfigProblem::Missing("TGM_DB_URL_TENANT_PURGE"))
        );
        assert!(check_tenant_purge(None, &[], None).contains(&ConfigProblem::ProfileMissing));
        assert!(
            check_tenant_purge(Some("production"), &present, Some("debug"))
                .iter()
                .any(|problem| matches!(problem, ConfigProblem::SqlxLogNotSilenced(_)))
        );
        for role in [
            Role::ControlPlane,
            Role::BotGateway,
            Role::MtprotoWorker,
            Role::Fanout,
            Role::Rule,
            Role::Delivery,
        ] {
            assert!(
                check(role, Some("production"), &present, None)
                    .contains(&ConfigProblem::Unexpected("TGM_DB_URL_TENANT_PURGE"))
            );
        }
    }

    #[test]
    fn shared_cleanup_configuration_is_an_independent_credential_boundary() {
        let present = ["TGM_PROFILE", "TGM_DB_URL_SHARED_CLEANUP"];
        assert!(check_shared_cleanup(Some("production"), &present, None).is_empty());
        for forbidden in known_names().iter().copied().chain(["DATABASE_URL"]) {
            if ["TGM_PROFILE", "TGM_DB_URL_SHARED_CLEANUP", "RUST_LOG"].contains(&forbidden) {
                continue;
            }
            let mut mixed = present.to_vec();
            mixed.push(forbidden);
            assert!(
                check_shared_cleanup(Some("production"), &mixed, None)
                    .contains(&ConfigProblem::Unexpected(forbidden))
            );
        }
        assert!(
            check_shared_cleanup(Some("production"), &[], None)
                .contains(&ConfigProblem::Missing("TGM_DB_URL_SHARED_CLEANUP"))
        );
        assert!(check_shared_cleanup(None, &[], None).contains(&ConfigProblem::ProfileMissing));
        assert!(
            check_shared_cleanup(Some("prod"), &present, None)
                .iter()
                .any(|problem| matches!(problem, ConfigProblem::ProfileUnknown(_)))
        );
        assert!(
            check_shared_cleanup(Some("production"), &present, Some("debug"))
                .iter()
                .any(|problem| matches!(problem, ConfigProblem::SqlxLogNotSilenced(_)))
        );
        for role in [
            Role::ControlPlane,
            Role::BotGateway,
            Role::MtprotoWorker,
            Role::Fanout,
            Role::Rule,
            Role::Delivery,
        ] {
            assert!(
                check(role, Some("production"), &present, None)
                    .contains(&ConfigProblem::Unexpected("TGM_DB_URL_SHARED_CLEANUP"))
            );
        }
    }

    /// 该角色的一份「刚好合规」的环境。用它当基线，每条测试只动一处。
    fn minimal(role: Role) -> Vec<&'static str> {
        let mut v: Vec<&'static str> = COMMON.to_vec();
        v.extend_from_slice(extra_required(role));
        v
    }

    /// 反证的锚：基线本身必须干净。没有这一条，下面每一条「恰好报 N 项」
    /// 都可能是基线自带问题凑出来的。
    #[test]
    fn minimal_env_is_clean() {
        for role in [
            Role::ControlPlane,
            Role::BotGateway,
            Role::MtprotoWorker,
            Role::Fanout,
            Role::Rule,
            Role::Delivery,
        ] {
            let p = check(role, Some("development"), &minimal(role), None);
            assert!(p.is_empty(), "{role:?} 的最小环境不该有问题：{p:?}");
        }
    }

    /// G5：`TGM_METRICS_LISTEN_ADDR` 是 control-plane 独有的**可选**项 ——
    /// 不设置不暴露指标；给了其他角色就是多配（§4.1）。
    #[test]
    fn metrics_listen_addr_is_optional_and_control_plane_only() {
        let base = minimal(Role::ControlPlane);
        assert!(check(Role::ControlPlane, Some("development"), &base, None).is_empty());
        let mut with_metrics = base.clone();
        with_metrics.push("TGM_METRICS_LISTEN_ADDR");
        assert!(
            check(Role::ControlPlane, Some("development"), &with_metrics, None).is_empty(),
            "control-plane 允许可选配置 metrics 监听"
        );
        for role in [
            Role::BotGateway,
            Role::MtprotoWorker,
            Role::Fanout,
            Role::Rule,
            Role::Delivery,
        ] {
            let mut names = minimal(role);
            names.push("TGM_METRICS_LISTEN_ADDR");
            assert!(
                check(role, Some("development"), &names, None)
                    .contains(&ConfigProblem::Unexpected("TGM_METRICS_LISTEN_ADDR")),
                "{role:?} 不得配置 metrics 监听"
            );
        }
    }

    /// getUpdates 轮询（PR #187）：`TGM_DB_URL_EXECUTION` 与三个
    /// `TGM_BOT_GATEWAY_POLLING*` 变量是 bot-gateway 的**可选**项 ——
    /// 开轮询时才需要，不开轮询时不要求；给了其他角色就是多配。
    /// 注意：轮询变量不在 known_names() 里（与 HTTP_PROXY 等同例），
    /// 所以这里只能验证 bot-gateway 侧放行；`TGM_DB_URL_EXECUTION`
    /// 在 known_names() 里，`Unexpected` 判定对它是有效的。
    #[test]
    fn bot_gateway_polling_vars_are_optional_and_bot_gateway_only() {
        let base = minimal(Role::BotGateway);
        assert!(check(Role::BotGateway, Some("development"), &base, None).is_empty());
        let mut with_polling = base.clone();
        with_polling.push("TGM_DB_URL_EXECUTION");
        with_polling.push("TGM_BOT_GATEWAY_POLLING");
        with_polling.push("TGM_BOT_GATEWAY_POLL_TIMEOUT_SECS");
        with_polling.push("TGM_BOT_GATEWAY_POLL_BASE_URL");
        assert!(
            check(Role::BotGateway, Some("development"), &with_polling, None).is_empty(),
            "bot-gateway 允许轮询变量与 TGM_DB_URL_EXECUTION"
        );
        // production 下不开轮询也不要求 TGM_DB_URL_EXECUTION：
        // Missing 判定只对 ControlPlane/MtprotoWorker/Delivery 要求它。
        assert!(
            check(Role::BotGateway, Some("production"), &base, None).is_empty(),
            "bot-gateway 在 production 下不配 TGM_DB_URL_EXECUTION 也不报错"
        );
        for role in [
            Role::ControlPlane,
            Role::MtprotoWorker,
            Role::Fanout,
            Role::Rule,
            Role::Delivery,
        ] {
            let mut names = minimal(role);
            names.push("TGM_DB_URL_EXECUTION");
            if matches!(role, Role::Fanout | Role::Rule) {
                assert!(
                    check(role, Some("development"), &names, None)
                        .contains(&ConfigProblem::Unexpected("TGM_DB_URL_EXECUTION")),
                    "{role:?} 不得配置 TGM_DB_URL_EXECUTION"
                );
            } else {
                assert!(
                    check(role, Some("development"), &names, None).is_empty(),
                    "{role:?} 本就允许 TGM_DB_URL_EXECUTION"
                );
            }
        }
    }

    /// §四 的元规则：全部缺失项一次性收齐，不是撞到第一个就退。
    #[test]
    fn all_missing_are_collected_at_once() {
        let p = check(Role::ControlPlane, Some("development"), &[], None);
        let missing: Vec<_> = p
            .iter()
            .filter(|x| matches!(x, ConfigProblem::Missing(_)))
            .collect();
        // TGM_PROFILE 走的是 ProfileMissing 那条，不重复报 Missing —— 这里按名字
        // 排掉而不是写 `COMMON.len() - 1`：往 COMMON 里加变量时这个数字要跟着动，
        // 而一个写死的减法看不出它减的是谁。
        let expect = COMMON.iter().filter(|n| **n != "TGM_PROFILE").count()
            + extra_required(Role::ControlPlane).len();
        assert_eq!(
            missing.len(),
            expect,
            "空环境应当一次报齐 {expect} 项，实际 {missing:?}"
        );
    }

    /// 元规则对 `TGM_PROFILE` 自己也要成立。这条钉的是一个真出现过的形状：
    /// `check` 早先收解析好的 `Profile`，于是调用方在解析失败时就早退了 ——
    /// profile 缺失或拼错时只报它一条，同时缺的别的变量下一轮才看见。
    #[test]
    fn profile_problems_do_not_hide_other_missing_vars() {
        for raw in [None, Some("prod")] {
            let p = check(Role::Rule, raw, &[], None);
            assert!(
                p.contains(&ConfigProblem::Missing("TGM_DB_URL_APP"))
                    && p.contains(&ConfigProblem::Missing("TGM_REDIS_URL")),
                "raw_profile={raw:?} 时别的缺失项被 profile 的问题挡住了：{p:?}"
            );
        }
    }

    /// 同一件事只报一行。`TGM_PROFILE` 同时在 `COMMON` 里，所以缺失时有两条
    /// 路径想报它 —— 报两行会让运维以为是两个问题。
    #[test]
    fn missing_profile_is_reported_once() {
        let env = minimal(Role::Rule);
        let p = check(Role::Rule, None, &env, None);
        assert_eq!(p, vec![ConfigProblem::ProfileMissing], "应当恰好这一条");
    }

    /// profile 定不下来时 §4.5 **判不了**（它以 `is_production` 为条件），
    /// 于是一个拼错 profile 的 production 部署会看到「RUST_LOG 没被报」——
    /// 那条根本没跑。代价换不掉，但不能长得像一条通过的检查：
    /// 这里钉住那条 problem 的文案必须把跳过说出来。
    #[test]
    fn a_skipped_rust_log_check_says_so() {
        let env = minimal(Role::Rule);
        let p = check(Role::Rule, Some("prod"), &env, Some("debug"));
        assert_eq!(
            p,
            vec![ConfigProblem::ProfileUnknown("prod".to_string())],
            "拼错的 profile 应当只报它自己，§4.5 无从判定：{p:?}"
        );
        assert!(
            p[0].to_string().contains("§4.5"),
            "没跑的检查必须在文案里现身：{}",
            p[0]
        );
    }

    /// §4.1「多配的项也要报」。ADR-0032 之后 control-plane 也持有 KEK 配置，
    /// 原例子换成 fanout：它不碰凭据，出现 TGM_LOCAL_KEK 必须报。
    #[test]
    fn fanout_with_local_kek_is_reported() {
        let mut env = minimal(Role::Fanout);
        env.push("TGM_LOCAL_KEK");
        let p = check(Role::Fanout, Some("development"), &env, None);
        assert_eq!(
            p,
            vec![ConfigProblem::Unexpected("TGM_LOCAL_KEK")],
            "应当恰好报这一项"
        );
    }

    /// ADR-0033：平台 api_hash 只给 delivery。mtproto-worker 用租户自带的 api_id，
    /// 拿到平台凭据就能绕开 ADR-0013 —— 必须报多配。
    #[test]
    fn platform_api_credentials_are_delivery_only() {
        let mut env = minimal(Role::MtprotoWorker);
        env.extend_from_slice(&["TGM_PLATFORM_API_ID", "TGM_PLATFORM_API_HASH"]);
        let p = check(Role::MtprotoWorker, Some("development"), &env, None);
        assert_eq!(
            p,
            vec![
                ConfigProblem::Unexpected("TGM_PLATFORM_API_ID"),
                ConfigProblem::Unexpected("TGM_PLATFORM_API_HASH"),
            ]
        );
        let mut missing = minimal(Role::Delivery);
        missing.retain(|name| *name != "TGM_PLATFORM_API_HASH");
        assert_eq!(
            check(Role::Delivery, Some("development"), &missing, None),
            vec![ConfigProblem::Missing("TGM_PLATFORM_API_HASH")]
        );
    }

    /// 片 2：S3 静态凭据只给媒体两端；片 3 起 fanout 跑对象清理也要。rule / control-plane
    /// 出现即多配；TGM_S3_REGION 是可选项，不配也不报缺。
    #[test]
    fn s3_credentials_are_media_roles_only() {
        for role in [Role::MtprotoWorker, Role::Delivery, Role::Fanout] {
            let mut env = minimal(role);
            assert!(env.contains(&"TGM_S3_SECRET_ACCESS_KEY"));
            env.push("TGM_S3_REGION");
            assert!(check(role, Some("development"), &env, None).is_empty());
            env.retain(|name| *name != "TGM_S3_ACCESS_KEY_ID");
            assert_eq!(
                check(role, Some("development"), &env, None),
                vec![ConfigProblem::Missing("TGM_S3_ACCESS_KEY_ID")]
            );
        }
        for role in [Role::Rule, Role::ControlPlane] {
            let mut env = minimal(role);
            env.extend_from_slice(&[
                "TGM_S3_ACCESS_KEY_ID",
                "TGM_S3_SECRET_ACCESS_KEY",
                "TGM_S3_REGION",
            ]);
            assert_eq!(
                check(role, Some("development"), &env, None),
                vec![
                    ConfigProblem::Unexpected("TGM_S3_ACCESS_KEY_ID"),
                    ConfigProblem::Unexpected("TGM_S3_SECRET_ACCESS_KEY"),
                    ConfigProblem::Unexpected("TGM_S3_REGION"),
                ],
                "{role:?}"
            );
        }
    }

    #[test]
    fn media_cleanup_database_url_is_fanout_only() {
        let mut env = minimal(Role::Fanout);
        assert!(env.contains(&"TGM_DB_URL_MEDIA_CLEANUP"));
        env.retain(|name| *name != "TGM_DB_URL_MEDIA_CLEANUP");
        assert_eq!(
            check(Role::Fanout, Some("development"), &env, None),
            vec![ConfigProblem::Missing("TGM_DB_URL_MEDIA_CLEANUP")]
        );
        for role in [
            Role::ControlPlane,
            Role::BotGateway,
            Role::MtprotoWorker,
            Role::Rule,
            Role::Delivery,
        ] {
            let mut role_env = minimal(role);
            role_env.push("TGM_DB_URL_MEDIA_CLEANUP");
            assert_eq!(
                check(role, Some("development"), &role_env, None),
                vec![ConfigProblem::Unexpected("TGM_DB_URL_MEDIA_CLEANUP")]
            );
        }
    }

    #[test]
    fn platform_cleanup_is_an_independent_credential_boundary() {
        let present = ["TGM_PROFILE", "TGM_DB_URL_PLATFORM_CLEANUP"];
        assert!(check_platform_cleanup(Some("development"), &present, None).is_empty());
        for name in known_names().iter().copied().chain(["DATABASE_URL"]) {
            if ["TGM_PROFILE", "TGM_DB_URL_PLATFORM_CLEANUP", "RUST_LOG"].contains(&name) {
                continue;
            }
            let names = ["TGM_PROFILE", "TGM_DB_URL_PLATFORM_CLEANUP", name];
            assert!(
                check_platform_cleanup(Some("development"), &names, None)
                    .contains(&ConfigProblem::Unexpected(name))
            );
        }
        assert!(
            check_platform_cleanup(Some("development"), &["TGM_PROFILE"], None)
                .contains(&ConfigProblem::Missing("TGM_DB_URL_PLATFORM_CLEANUP"))
        );
        for role in [
            Role::ControlPlane,
            Role::BotGateway,
            Role::MtprotoWorker,
            Role::Fanout,
            Role::Rule,
            Role::Delivery,
        ] {
            let mut names = minimal(role);
            names.push("TGM_DB_URL_PLATFORM_CLEANUP");
            assert!(
                check(role, Some("development"), &names, None)
                    .contains(&ConfigProblem::Unexpected("TGM_DB_URL_PLATFORM_CLEANUP"))
            );
        }
        for problems in [
            check_auth_cleanup(Some("development"), &present, None),
            check_tenant_cleanup(Some("development"), &present, None),
            check_shared_cleanup(Some("development"), &present, None),
        ] {
            assert!(problems.contains(&ConfigProblem::Unexpected("TGM_DB_URL_PLATFORM_CLEANUP")));
        }
    }

    /// 反证上一条不是「凡是 TGM_LOCAL_KEK 都报」：bot-gateway 与 control-plane 上它是允许的。
    /// 没有这一条，一个把 TGM_LOCAL_KEK 写进 NEVER 的版本也会让上一条绿，
    /// 而那会让 backend=env 的本地开发整个起不来。
    #[test]
    fn same_var_is_allowed_on_a_role_that_needs_it() {
        for role in [Role::BotGateway, Role::ControlPlane] {
            let mut env = minimal(role);
            env.push("TGM_LOCAL_KEK");
            let p = check(role, Some("development"), &env, None);
            assert!(p.is_empty(), "{role:?} 带 TGM_LOCAL_KEK 不该报：{p:?}");
        }
    }

    /// 出站 HTTPS 代理：只放行面向 Telegram 的三个角色，其余角色不放行。
    /// 代理变量是可选项，不进 COMMON/extra_required；不进 known_names()。
    #[test]
    fn egress_proxy_is_allowed_only_for_telegram_facing_roles() {
        const PROXY: &[&str] = &["HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY"];
        for role in [Role::ControlPlane, Role::BotGateway, Role::Delivery] {
            for name in PROXY {
                assert!(
                    super::allowed(role).contains(name),
                    "{role:?} 应允许 {name}"
                );
            }
            let mut env = minimal(role);
            env.extend_from_slice(PROXY);
            assert!(
                check(role, Some("development"), &env, None).is_empty(),
                "{role:?} 带代理变量不该报"
            );
        }
        for role in [Role::MtprotoWorker, Role::Fanout, Role::Rule] {
            for name in PROXY {
                assert!(
                    !super::allowed(role).contains(name),
                    "{role:?} 不应允许 {name}"
                );
            }
        }
    }

    /// QR 登录默认 MTProto 代理：只放行 control-plane（扫码跑在控制面）。
    /// 可选项，不进 COMMON/extra_required；不进 known_names()。
    #[test]
    fn mtproto_proxy_is_allowed_only_for_control_plane() {
        assert!(
            super::allowed(Role::ControlPlane).contains(&"TGM_MTPROTO_PROXY_URL"),
            "control-plane 应允许 TGM_MTPROTO_PROXY_URL"
        );
        let mut env = minimal(Role::ControlPlane);
        env.push("TGM_MTPROTO_PROXY_URL");
        assert!(
            check(Role::ControlPlane, Some("development"), &env, None).is_empty(),
            "control-plane 带 TGM_MTPROTO_PROXY_URL 不该报"
        );
        for role in [
            Role::BotGateway,
            Role::Delivery,
            Role::MtprotoWorker,
            Role::Fanout,
            Role::Rule,
        ] {
            assert!(
                !super::allowed(role).contains(&"TGM_MTPROTO_PROXY_URL"),
                "{role:?} 不应允许 TGM_MTPROTO_PROXY_URL"
            );
        }
    }

    /// ADR-0032：control-plane 走 kms 时同样要求关掉 IMDS，与三个解密角色同一套预检。
    #[test]
    fn control_plane_kms_backend_is_checked() {
        const ARN: Option<&str> = Some("arn:aws:kms:eu-west-1:123456789012:key/example");
        assert_eq!(
            check_kek_backend(
                Role::ControlPlane,
                Some("kms"),
                ARN,
                None,
                None,
                None,
                None,
                None
            ),
            vec![ConfigProblem::AwsImdsNotDisabled]
        );
        assert!(
            check_kek_backend(
                Role::Fanout,
                Some("kms"),
                None,
                None,
                None,
                None,
                None,
                None
            )
            .is_empty()
        );
    }

    const IMDS_OFF: Option<&str> = Some("true");

    #[test]
    fn kms_backend_requires_imds_disabled() {
        const ARN: Option<&str> = Some("arn:aws:kms:eu-west-1:123456789012:key/example");
        for value in [None, Some(""), Some("false"), Some("1")] {
            assert_eq!(
                check_kek_backend(
                    Role::Delivery,
                    Some("kms"),
                    ARN,
                    None,
                    value,
                    None,
                    None,
                    None
                ),
                vec![ConfigProblem::AwsImdsNotDisabled],
                "AWS_EC2_METADATA_DISABLED={value:?} 不该放行"
            );
        }
        assert!(
            check_kek_backend(
                Role::Delivery,
                Some("kms"),
                ARN,
                None,
                Some("TRUE"),
                None,
                None,
                None
            )
            .is_empty()
        );
        assert!(
            check_kek_backend(
                Role::Delivery,
                Some("env"),
                None,
                Some("local-secret"),
                None,
                None,
                None,
                None
            )
            .is_empty(),
            "env 后端不经过 AWS 凭据链，不该要求禁用 IMDS"
        );
    }

    #[test]
    fn kms_endpoint_override_requires_acknowledgement_in_production() {
        let arn = Some("arn:aws:kms:eu-west-1:123456789012:key/example");
        let endpoint = Some("http://127.0.0.1:4599");
        // development 不要求确认：过渡环境的默认档。
        assert!(
            check_kek_backend(
                Role::Delivery,
                Some("kms"),
                arn,
                None,
                Some("true"),
                endpoint,
                None,
                Some("development"),
            )
            .is_empty()
        );
        // production 下没确认、确认值写错，都拒绝。
        for ack in [None, Some("yes"), Some("LOCAL-DEV-ONLY")] {
            assert_eq!(
                check_kek_backend(
                    Role::Delivery,
                    Some("kms"),
                    arn,
                    None,
                    Some("true"),
                    endpoint,
                    ack,
                    Some("production"),
                ),
                vec![ConfigProblem::KmsEndpointOverrideNotAcknowledged]
            );
        }
        // 逐字匹配才放行。
        assert!(
            check_kek_backend(
                Role::Delivery,
                Some("kms"),
                arn,
                None,
                Some("true"),
                endpoint,
                Some(KMS_ENDPOINT_INSECURE_ACK),
                Some("production"),
            )
            .is_empty()
        );
        // 没设 endpoint（含空串）时不要求确认，真实 AWS 路径不受影响。
        for unset in [None, Some("")] {
            assert!(
                check_kek_backend(
                    Role::Delivery,
                    Some("kms"),
                    arn,
                    None,
                    Some("true"),
                    unset,
                    None,
                    Some("production"),
                )
                .is_empty()
            );
        }
        // 不使用 KEK 的角色整条检查跳过。
        assert!(
            check_kek_backend(
                Role::Rule,
                Some("kms"),
                None,
                None,
                None,
                endpoint,
                None,
                Some("production"),
            )
            .is_empty()
        );
    }

    #[test]
    fn aws_static_credentials_reject_every_shadowed_source() {
        for source in [
            "AWS_PROFILE",
            "AWS_CONFIG_FILE",
            "AWS_SHARED_CREDENTIALS_FILE",
            "AWS_ROLE_ARN",
            "AWS_WEB_IDENTITY_TOKEN_FILE",
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
        ] {
            for key in [
                ["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"].as_slice(),
                ["AWS_ACCESS_KEY_ID"].as_slice(),
                ["AWS_SECRET_ACCESS_KEY"].as_slice(),
            ] {
                let mut env = minimal(Role::Delivery);
                env.extend_from_slice(key);
                env.push(source);
                assert!(
                    check(Role::Delivery, Some("development"), &env, None)
                        .contains(&ConfigProblem::AwsStaticCredentialsShadowSource(source)),
                    "{key:?} 与 {source} 并存应被拒绝"
                );
            }

            let mut alone = minimal(Role::Delivery);
            alone.push(source);
            assert!(
                check(Role::Delivery, Some("development"), &alone, None).is_empty(),
                "单独使用 {source} 不该报"
            );
        }
    }

    #[test]
    fn kms_backend_requires_arn_and_excludes_local_key() {
        assert_eq!(
            check_kek_backend(
                Role::Delivery,
                Some("kms"),
                None,
                None,
                IMDS_OFF,
                None,
                None,
                None
            ),
            vec![ConfigProblem::MissingKmsKeyArn]
        );
        assert_eq!(
            check_kek_backend(
                Role::BotGateway,
                Some("kms"),
                Some("arn:aws:kms:eu-west-1:123456789012:key/example"),
                Some("local-secret"),
                IMDS_OFF,
                None,
                None,
                None
            ),
            vec![ConfigProblem::UnexpectedLocalKek]
        );
        assert!(
            check_kek_backend(
                Role::MtprotoWorker,
                Some("kms"),
                Some("arn:aws:kms:eu-west-1:123456789012:key/example"),
                None,
                IMDS_OFF,
                None,
                None,
                None
            )
            .is_empty()
        );
    }

    #[test]
    fn env_backend_requires_local_key_and_excludes_kms_arn() {
        assert_eq!(
            check_kek_backend(
                Role::Delivery,
                Some("env"),
                None,
                None,
                None,
                None,
                None,
                None
            ),
            vec![ConfigProblem::MissingLocalKek]
        );
        assert_eq!(
            check_kek_backend(
                Role::BotGateway,
                Some("env"),
                Some("arn:aws:kms:eu-west-1:123456789012:key/example"),
                Some("local-secret"),
                IMDS_OFF,
                None,
                None,
                None
            ),
            vec![ConfigProblem::UnexpectedKmsKeyArn]
        );
    }

    #[test]
    fn rejects_unknown_kek_backend_and_ignores_roles_without_kek() {
        assert_eq!(
            check_kek_backend(
                Role::Delivery,
                Some("other"),
                None,
                None,
                None,
                None,
                None,
                None
            ),
            vec![ConfigProblem::InvalidKekBackend]
        );
        assert!(
            check_kek_backend(
                Role::Rule,
                Some("kms"),
                None,
                None,
                IMDS_OFF,
                None,
                None,
                None
            )
            .is_empty()
        );
    }

    #[test]
    fn openbao_backend_requires_https_configuration_and_excludes_other_backends() {
        let base = OpenBaoBackendEnv {
            backend: Some("openbao"),
            addr: Some("https://127.0.0.1:8200/"),
            token: Some("token"),
            key: Some("tgm-kek"),
            key_version: Some("1"),
            cacert: None,
            kms_key_arn: None,
            local_kek: None,
            kms_endpoint: None,
            kms_ack: None,
            imds_disabled: None,
            present: &[],
        };
        assert!(check_openbao_backend(Role::Delivery, &base).is_empty());
        assert_eq!(
            check_openbao_backend(
                Role::Delivery,
                &OpenBaoBackendEnv {
                    addr: Some("http://127.0.0.1:8200"),
                    token: None,
                    key: None,
                    key_version: None,
                    ..base
                },
            ),
            vec![
                ConfigProblem::MissingOpenBao("TGM_OPENBAO_TOKEN"),
                ConfigProblem::MissingOpenBao("TGM_OPENBAO_KEY"),
                ConfigProblem::MissingOpenBao("TGM_OPENBAO_KEY_VERSION"),
                ConfigProblem::InvalidOpenBaoAddress,
            ]
        );
        assert_eq!(
            check_openbao_backend(
                Role::Delivery,
                &OpenBaoBackendEnv {
                    key: Some("../tgm-kek"),
                    ..base
                },
            ),
            vec![ConfigProblem::InvalidOpenBaoKey]
        );
        assert_eq!(
            check_openbao_backend(
                Role::Delivery,
                &OpenBaoBackendEnv {
                    key_version: Some("0"),
                    ..base
                },
            ),
            vec![ConfigProblem::InvalidOpenBaoKeyVersion]
        );
        assert_eq!(
            check_openbao_backend(
                Role::Delivery,
                &OpenBaoBackendEnv {
                    addr: Some("https://bao.internal:8200"),
                    ..base
                },
            ),
            vec![ConfigProblem::InvalidOpenBaoAddress]
        );
        assert_eq!(
            check_openbao_backend(
                Role::ControlPlane,
                &OpenBaoBackendEnv {
                    kms_key_arn: Some("arn:aws:kms:eu-west-1:123456789012:key/example"),
                    ..base
                },
            ),
            vec![ConfigProblem::UnexpectedOpenBaoBackendVariable]
        );
        assert!(
            check_openbao_backend(
                Role::Rule,
                &OpenBaoBackendEnv {
                    addr: None,
                    token: None,
                    key: None,
                    key_version: None,
                    ..base
                },
            )
            .is_empty()
        );
        assert_eq!(
            check_openbao_backend(
                Role::Delivery,
                &OpenBaoBackendEnv {
                    backend: Some("kms"),
                    addr: None,
                    token: Some("leaked-token"),
                    key: None,
                    key_version: None,
                    imds_disabled: IMDS_OFF,
                    ..base
                },
            ),
            vec![ConfigProblem::UnexpectedOpenBaoBackendVariable]
        );
        assert_eq!(
            check_openbao_backend(
                Role::Delivery,
                &OpenBaoBackendEnv {
                    present: &["AWS_ACCESS_KEY_ID"],
                    ..base
                },
            ),
            vec![ConfigProblem::UnexpectedOpenBaoBackendVariable]
        );
    }
    #[test]
    fn aws_session_credentials_are_allowed_for_kms_roles() {
        for role in [Role::BotGateway, Role::MtprotoWorker, Role::Delivery] {
            let mut env = minimal(role);
            env.extend_from_slice(&[
                "AWS_ACCESS_KEY_ID",
                "AWS_SECRET_ACCESS_KEY",
                "AWS_SESSION_TOKEN",
            ]);
            assert!(
                check(role, Some("development"), &env, None).is_empty(),
                "{role:?} 应允许 AWS 默认凭据链环境变量"
            );
        }
    }

    #[test]
    fn approved_aws_credential_sources_are_limited_to_kms_roles() {
        let sources = [
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "AWS_PROFILE",
            "AWS_CONFIG_FILE",
            "AWS_SHARED_CREDENTIALS_FILE",
            "AWS_REGION",
            "AWS_DEFAULT_REGION",
            "AWS_ROLE_ARN",
            "AWS_ROLE_SESSION_NAME",
            "AWS_WEB_IDENTITY_TOKEN_FILE",
            "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
            "AWS_CONTAINER_CREDENTIALS_FULL_URI",
            "AWS_CONTAINER_AUTHORIZATION_TOKEN",
            "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
            "AWS_EC2_METADATA_DISABLED",
        ];
        for role in [
            Role::ControlPlane,
            Role::BotGateway,
            Role::MtprotoWorker,
            Role::Delivery,
        ] {
            let mut env = minimal(role);
            env.extend_from_slice(&sources);
            assert!(
                check(role, Some("development"), &env, None)
                    .iter()
                    .all(|problem| !matches!(problem, ConfigProblem::Unexpected(_))),
                "{role:?} 应允许已登记的 AWS 凭据来源"
            );
        }

        for role in [Role::Fanout, Role::Rule] {
            for source in sources {
                let mut env = minimal(role);
                env.push(source);
                assert!(
                    check(role, Some("development"), &env, None)
                        .contains(&ConfigProblem::Unexpected(source)),
                    "{role:?} 不应允许 {source}"
                );
            }
        }
    }

    #[test]
    fn aws_static_credentials_must_be_a_complete_pair() {
        for partial in [
            ["AWS_ACCESS_KEY_ID"].as_slice(),
            ["AWS_SECRET_ACCESS_KEY"].as_slice(),
        ] {
            let mut env = minimal(Role::Delivery);
            env.extend_from_slice(partial);
            assert!(
                check(Role::Delivery, Some("development"), &env, None)
                    .contains(&ConfigProblem::IncompleteAwsStaticCredentials)
            );
        }

        let mut complete = minimal(Role::Delivery);
        complete.extend_from_slice(&["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"]);
        assert!(check(Role::Delivery, Some("development"), &complete, None).is_empty());
    }

    #[test]
    fn aws_endpoint_overrides_are_rejected_for_all_roles() {
        for role in [
            Role::ControlPlane,
            Role::BotGateway,
            Role::MtprotoWorker,
            Role::Fanout,
            Role::Rule,
            Role::Delivery,
        ] {
            for override_name in [
                "AWS_ENDPOINT_URL",
                "AWS_ENDPOINT_URL_KMS",
                "AWS_ENDPOINT_URL_STS",
                "AWS_EC2_METADATA_SERVICE_ENDPOINT",
                "AWS_EC2_METADATA_SERVICE_ENDPOINT_MODE",
            ] {
                let mut env = minimal(role);
                env.push(override_name);
                assert!(
                    check(role, Some("development"), &env, None)
                        .contains(&ConfigProblem::Unexpected(override_name)),
                    "{role:?} 不应允许 {override_name}"
                );
            }
        }
    }

    /// §二 末段那条硬纪律：常驻进程不得持有 owner 连接串。
    /// 对每个角色都验一遍 —— 它不是某个角色的规则。
    #[test]
    fn owner_url_is_refused_for_every_role() {
        for role in [
            Role::ControlPlane,
            Role::BotGateway,
            Role::MtprotoWorker,
            Role::Fanout,
            Role::Rule,
            Role::Delivery,
        ] {
            let mut env = minimal(role);
            env.push("TGM_DB_URL_OWNER");
            let p = check(role, Some("development"), &env, None);
            assert!(
                p.contains(&ConfigProblem::Unexpected("TGM_DB_URL_OWNER")),
                "{role:?} 持有 owner 连接串竟然没报：{p:?}"
            );
        }
    }

    /// 未知变量名不报。这条是保护检查本身的可用性：
    /// 真实环境里有 PATH/HOME/LANG 一堆东西，按「不在白名单就报」
    /// 会让这条检查在任何地方都报几十条，那等于没有它。
    #[test]
    fn unknown_names_are_ignored() {
        let mut env = minimal(Role::Rule);
        env.extend_from_slice(&["PATH", "HOME", "LANG", "HOSTNAME"]);
        let p = check(Role::Rule, Some("development"), &env, None);
        assert!(p.is_empty(), "无关的环境变量不该报：{p:?}");
    }

    /// §4.5。三种形态都要覆盖：不给（走默认，放过）、给了含 sqlx=warn（放过）、
    /// 给了不含（production 下报）。
    #[test]
    fn rust_log_must_silence_sqlx_in_production() {
        let env = minimal(Role::Rule);
        let cases: [(Option<&str>, bool); 4] = [
            (None, false),
            (Some("info,sqlx=warn"), false),
            (Some("debug"), true),
            (Some("info,sqlx=debug"), true),
        ];
        for (filter, should_report) in cases {
            let p = check(Role::Rule, Some("production"), &env, filter);
            let reported = p
                .iter()
                .any(|x| matches!(x, ConfigProblem::SqlxLogNotSilenced(_)));
            assert_eq!(
                reported, should_report,
                "RUST_LOG={filter:?} 的判定不对：{p:?}"
            );
        }
    }

    /// 上一条只在 production 下成立。development 下同一个 RUST_LOG 必须放过 ——
    /// 否则本地开发调 sqlx 日志就得改 profile，而那条路通向「production 也开着」。
    #[test]
    fn rust_log_is_not_checked_in_development() {
        let env = minimal(Role::Rule);
        let p = check(Role::Rule, Some("development"), &env, Some("debug"));
        assert!(p.is_empty(), "development 下不该管 RUST_LOG：{p:?}");
    }

    #[test]
    fn oidc_algorithm_configuration_is_closed_over_supported_public_key_algorithms() {
        assert_eq!(validate_oidc_alg("RS256"), Ok(OidcSigningAlgorithm::Rs256));
        assert_eq!(validate_oidc_alg("ES256"), Ok(OidcSigningAlgorithm::Es256));
        for invalid in ["EdDSA", "ES256K", "none", "HS256", "", "RS384"] {
            assert_eq!(
                validate_oidc_alg(invalid),
                Err(ConfigProblem::InvalidOidcAlgorithm(invalid.to_owned()))
            );
        }
    }
}
