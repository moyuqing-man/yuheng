//! 连接器契约与注册表（`channel.connector@1` / `pricing.provider@1`）。
//!
//! 每个连接器声明：id / 名称 / 分组 / 授权方式（mode）/ 能力（capabilities）/ 权限清单（scopes）/
//! 操作指引 / 字段清单。字段分两类：`secret=true` 落 DPAPI 密钥库，其余落非敏感配置。
//! 未支持的平台明确 `supported=false` + 原因 + 替代方案，不提供假开关。

use crate::json::Json;

#[derive(Debug, Clone, Copy)]
pub struct FieldDef {
    pub name: &'static str,
    pub label: &'static str,
    /// text / password / url / number / select / path
    pub kind: &'static str,
    pub secret: bool,
    pub required: bool,
    /// 留空表示所有 mode 通用
    pub mode: &'static str,
    pub default: &'static str,
    pub placeholder: &'static str,
    pub help: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct ConnectorDef {
    pub id: &'static str,
    pub name: &'static str,
    /// channel / pricing / extension
    pub group: &'static str,
    pub summary: &'static str,
    pub modes: &'static [&'static str],
    pub default_mode: &'static str,
    /// 能力键：outbound / inbound / card_callback / url_buttons / search / price / moq / lead_time
    pub capabilities: &'static [&'static str],
    pub scopes: &'static [&'static str],
    pub supported: bool,
    pub unsupported_reason: &'static str,
    pub alternatives: &'static [&'static str],
    pub guide: &'static str,
    pub docs_url: &'static str,
    /// 入站/按钮回调是否需要长连接 sidecar
    pub sidecar_required: bool,
    pub fields: &'static [FieldDef],
}

const F_FEISHU_HOOK_URL: FieldDef = FieldDef {
    name: "webhook_url",
    label: "Webhook 地址",
    kind: "password",
    secret: true,
    required: true,
    mode: "webhook",
    default: "",
    placeholder: "https://open.feishu.cn/open-apis/bot/v2/hook/…",
    help: "飞书群自定义机器人的 Webhook 地址（只写不读）",
};
const F_FEISHU_HOOK_SECRET: FieldDef = FieldDef {
    name: "secret",
    label: "签名密钥（可选）",
    kind: "password",
    secret: true,
    required: false,
    mode: "webhook",
    default: "",
    placeholder: "群机器人安全设置里的签名密钥",
    help: "开启「签名校验」时填写；用于计算 timestamp + HMAC 签名",
};
const F_FEISHU_APP_ID: FieldDef = FieldDef {
    name: "app_id",
    label: "App ID",
    kind: "text",
    secret: false,
    required: true,
    mode: "app_credentials",
    default: "",
    placeholder: "cli_xxxxxxxx",
    help: "飞书开放平台 → 企业自建应用 → 凭证",
};
const F_FEISHU_APP_SECRET: FieldDef = FieldDef {
    name: "app_secret",
    label: "App Secret",
    kind: "password",
    secret: true,
    required: true,
    mode: "app_credentials",
    default: "",
    placeholder: "应用凭证里的 App Secret（只写不读）",
    help: "仅用于换取 tenant_access_token",
};
const F_FEISHU_VERIFY_TOKEN: FieldDef = FieldDef {
    name: "verification_token",
    label: "Verification Token",
    kind: "password",
    secret: true,
    required: false,
    mode: "app_credentials",
    default: "",
    placeholder: "事件与回调 → 加密策略里的 Verification Token",
    help: "入站事件验签必填；也可用 Encrypt Key 做签名校验",
};
const F_FEISHU_ENCRYPT_KEY: FieldDef = FieldDef {
    name: "encrypt_key",
    label: "Encrypt Key（可选）",
    kind: "password",
    secret: true,
    required: false,
    mode: "app_credentials",
    default: "",
    placeholder: "事件加密密钥",
    help: "配置后可校验 x-lark-signature（sha256(timestamp+nonce+encrypt_key+body)）",
};
const F_FEISHU_TARGET: FieldDef = FieldDef {
    name: "target",
    label: "测试接收群 chat_id",
    kind: "text",
    secret: false,
    required: false,
    mode: "app_credentials",
    default: "",
    placeholder: "oc_xxxxxxxx（可选，测试卡片发到这个群）",
    help: "留空则用白名单里第一个群",
};
const F_FEISHU_API_BASE: FieldDef = FieldDef {
    name: "api_base",
    label: "API 地址（高级）",
    kind: "url",
    secret: false,
    required: false,
    mode: "app_credentials",
    default: "https://open.feishu.cn",
    placeholder: "https://open.feishu.cn",
    help: "默认官方地址；自建代理或本地 mock 时可改",
};

const F_WECOM_HOOK_URL: FieldDef = FieldDef {
    name: "webhook_url",
    label: "群机器人 Webhook 地址",
    kind: "password",
    secret: true,
    required: true,
    mode: "webhook",
    default: "",
    placeholder: "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=…",
    help: "企业微信群机器人 Webhook，只写不读",
};
const F_WECOM_CORP: FieldDef = FieldDef {
    name: "corp_id",
    label: "企业 ID（CorpID）",
    kind: "text",
    secret: false,
    required: true,
    mode: "app_credentials",
    default: "",
    placeholder: "wwxxxxxxxx",
    help: "自建应用需要可信域名/桥接，首版仅登记不启用",
};
const F_WECOM_AGENT: FieldDef = FieldDef {
    name: "agent_id",
    label: "AgentId",
    kind: "text",
    secret: false,
    required: true,
    mode: "app_credentials",
    default: "",
    placeholder: "1000001",
    help: "",
};
const F_WECOM_SECRET: FieldDef = FieldDef {
    name: "app_secret",
    label: "应用 Secret",
    kind: "password",
    secret: true,
    required: true,
    mode: "app_credentials",
    default: "",
    placeholder: "自建应用 Secret（只写不读）",
    help: "",
};

const F_WEBHOOK_URL: FieldDef = FieldDef {
    name: "url",
    label: "接收地址（URL）",
    kind: "password",
    secret: true,
    required: true,
    mode: "webhook",
    default: "",
    placeholder: "https://example.com/hook 或 http://127.0.0.1:9000/hook",
    help: "支持 http/https；URL 可能含 token，按密文保管",
};
const F_WEBHOOK_SECRET: FieldDef = FieldDef {
    name: "secret",
    label: "共享密钥（HMAC）",
    kind: "password",
    secret: true,
    required: false,
    mode: "webhook",
    default: "",
    placeholder: "自定义共享密钥；入站验签也会用到",
    help: "出站：X-Yuheng-Signature = sha256=HMAC-SHA256(secret, \"<ts>.<body>\")",
};
const F_WEBHOOK_TEMPLATE: FieldDef = FieldDef {
    name: "template",
    label: "消息模板（可选）",
    kind: "text",
    secret: false,
    required: false,
    mode: "webhook",
    default: "",
    placeholder: "留空发默认 JSON；可写 {\"text\":\"{{title}}\\n{{body}}\"}",
    help: "支持占位符 {{title}} / {{body}} / {{at}}",
};

const F_MAIL_HOST: FieldDef = FieldDef {
    name: "smtp_host",
    label: "SMTP 服务器",
    kind: "text",
    secret: false,
    required: true,
    mode: "smtp",
    default: "",
    placeholder: "smtp.example.com",
    help: "",
};
const F_MAIL_PORT: FieldDef = FieldDef {
    name: "smtp_port",
    label: "端口",
    kind: "number",
    secret: false,
    required: false,
    mode: "smtp",
    default: "465",
    placeholder: "465 / 587 / 25",
    help: "",
};
const F_MAIL_SEC: FieldDef = FieldDef {
    name: "security",
    label: "加密方式",
    kind: "select",
    secret: false,
    required: false,
    mode: "smtp",
    default: "ssl",
    placeholder: "ssl / starttls / plain",
    help: "465 用 ssl，587 用 starttls",
};
const F_MAIL_USER: FieldDef = FieldDef {
    name: "username",
    label: "账号",
    kind: "text",
    secret: false,
    required: false,
    mode: "smtp",
    default: "",
    placeholder: "you@example.com",
    help: "",
};
const F_MAIL_PASS: FieldDef = FieldDef {
    name: "password",
    label: "授权码 / 密码",
    kind: "password",
    secret: true,
    required: true,
    mode: "smtp",
    default: "",
    placeholder: "邮箱授权码（不是登录密码，只写不读）",
    help: "",
};
const F_MAIL_FROM: FieldDef = FieldDef {
    name: "from_addr",
    label: "发件人",
    kind: "text",
    secret: false,
    required: true,
    mode: "smtp",
    default: "",
    placeholder: "you@example.com",
    help: "",
};
const F_MAIL_TO: FieldDef = FieldDef {
    name: "to_addr",
    label: "收件人",
    kind: "text",
    secret: false,
    required: true,
    mode: "smtp",
    default: "",
    placeholder: "buyer@example.com",
    help: "测试与默认收件地址",
};

const F_OAUTH_AUTH_URL: FieldDef = FieldDef {
    name: "auth_url",
    label: "授权地址",
    kind: "url",
    secret: false,
    required: true,
    mode: "oauth2_pkce",
    default: "",
    placeholder: "https://provider.example.com/oauth/authorize",
    help: "",
};
const F_OAUTH_TOKEN_URL: FieldDef = FieldDef {
    name: "token_url",
    label: "Token 地址",
    kind: "url",
    secret: false,
    required: false,
    mode: "oauth2_pkce",
    default: "",
    placeholder: "https://provider.example.com/oauth/token",
    help: "回调时用 code + code_verifier 换取 token",
};
const F_OAUTH_CLIENT_ID: FieldDef = FieldDef {
    name: "client_id",
    label: "Client ID",
    kind: "text",
    secret: false,
    required: true,
    mode: "oauth2_pkce",
    default: "",
    placeholder: "client_id",
    help: "",
};
const F_OAUTH_CLIENT_SECRET: FieldDef = FieldDef {
    name: "client_secret",
    label: "Client Secret（可选）",
    kind: "password",
    secret: true,
    required: false,
    mode: "oauth2_pkce",
    default: "",
    placeholder: "公共客户端可留空（PKCE）",
    help: "",
};
const F_OAUTH_SCOPE: FieldDef = FieldDef {
    name: "scope",
    label: "Scope（只读）",
    kind: "text",
    secret: false,
    required: false,
    mode: "oauth2_pkce",
    default: "read",
    placeholder: "read",
    help: "",
};
const F_OAUTH_REDIRECT: FieldDef = FieldDef {
    name: "redirect_uri",
    label: "回调地址",
    kind: "text",
    secret: false,
    required: false,
    mode: "oauth2_pkce",
    default: "http://127.0.0.1:7420/connectors/oauth/callback",
    placeholder: "http://127.0.0.1:7420/connectors/oauth/callback",
    help: "本机回环回调地址",
};

const F_PRICE_API_KEY: FieldDef = FieldDef {
    name: "api_key",
    label: "API Key",
    kind: "password",
    secret: true,
    required: true,
    mode: "api_key",
    default: "",
    placeholder: "你自备的开放平台 API Key（只写不读）",
    help: "",
};
const F_PRICE_APP_KEY: FieldDef = FieldDef {
    name: "app_key",
    label: "AppKey",
    kind: "text",
    secret: false,
    required: true,
    mode: "app_credentials",
    default: "",
    placeholder: "开放平台 AppKey",
    help: "",
};
const F_PRICE_APP_SECRET: FieldDef = FieldDef {
    name: "app_secret",
    label: "AppSecret",
    kind: "password",
    secret: true,
    required: true,
    mode: "app_credentials",
    default: "",
    placeholder: "开放平台 AppSecret（只写不读）",
    help: "",
};
const F_PRICE_ENDPOINT: FieldDef = FieldDef {
    name: "endpoint",
    label: "只读查询接口地址",
    kind: "url",
    secret: false,
    required: true,
    mode: "",
    default: "",
    placeholder: "https://…（POST JSON {q}）",
    help: "pricing.provider@1：POST {q}，返回 {items:[{mpn,name,price,currency,moq,lead_time_days,url,supplier,sku}]}；可指向你自建的适配网关",
};
const F_PRICE_CACHE: FieldDef = FieldDef {
    name: "cache_ttl_hours",
    label: "缓存 TTL（小时）",
    kind: "number",
    secret: false,
    required: false,
    mode: "",
    default: "24",
    placeholder: "24",
    help: "默认 24h；命中缓存不发请求",
};
const F_PRICE_CSV: FieldDef = FieldDef {
    name: "csv_path",
    label: "CSV 价目表路径",
    kind: "path",
    secret: false,
    required: true,
    mode: "none",
    default: ".yuheng/pricing/pricebook.csv",
    placeholder: ".yuheng/pricing/pricebook.csv",
    help: "相对项目根；列：mpn,name,price,currency,moq,lead_time_days,url,supplier,sku",
};

const F_PRICE_HTTP_KEY: FieldDef = FieldDef {
    name: "api_key",
    label: "API Key（可选）",
    kind: "password",
    secret: true,
    required: false,
    mode: "api_key",
    default: "",
    placeholder: "如需鉴权填 Bearer Key（只写不读）",
    help: "",
};
const F_PRICE_HTTP_ENDPOINT: FieldDef = FieldDef {
    name: "endpoint",
    label: "价目源地址（URL）",
    kind: "url",
    secret: false,
    required: true,
    mode: "",
    default: "",
    placeholder: "http://127.0.0.1:9000/price 或 https://…",
    help: "POST JSON {q}，返回 {items:[…]}；支持 http/https（可接本地 mock 源）",
};

const FIELDS_FEISHU: &[FieldDef] = &[
    F_FEISHU_HOOK_URL,
    F_FEISHU_HOOK_SECRET,
    F_FEISHU_APP_ID,
    F_FEISHU_APP_SECRET,
    F_FEISHU_VERIFY_TOKEN,
    F_FEISHU_ENCRYPT_KEY,
    F_FEISHU_TARGET,
    F_FEISHU_API_BASE,
];
const FIELDS_WECOM: &[FieldDef] = &[
    F_WECOM_HOOK_URL,
    F_WECOM_CORP,
    F_WECOM_AGENT,
    F_WECOM_SECRET,
];
const FIELDS_WEBHOOK: &[FieldDef] = &[F_WEBHOOK_URL, F_WEBHOOK_SECRET, F_WEBHOOK_TEMPLATE];
const FIELDS_EMAIL: &[FieldDef] = &[
    F_MAIL_HOST, F_MAIL_PORT, F_MAIL_SEC, F_MAIL_USER, F_MAIL_PASS, F_MAIL_FROM, F_MAIL_TO,
];
const FIELDS_OAUTH: &[FieldDef] = &[
    F_OAUTH_AUTH_URL,
    F_OAUTH_TOKEN_URL,
    F_OAUTH_CLIENT_ID,
    F_OAUTH_CLIENT_SECRET,
    F_OAUTH_SCOPE,
    F_OAUTH_REDIRECT,
];
const FIELDS_PRICING_KEY: &[FieldDef] = &[F_PRICE_API_KEY, F_PRICE_ENDPOINT, F_PRICE_CACHE];
const FIELDS_PRICING_APP: &[FieldDef] = &[
    F_PRICE_APP_KEY,
    F_PRICE_APP_SECRET,
    F_PRICE_ENDPOINT,
    F_PRICE_CACHE,
];
const FIELDS_PRICING_HTTP: &[FieldDef] = &[F_PRICE_HTTP_ENDPOINT, F_PRICE_HTTP_KEY, F_PRICE_CACHE];
const FIELDS_PRICING_CSV: &[FieldDef] = &[F_PRICE_CSV, F_PRICE_CACHE];

pub static CONNECTORS: &[ConnectorDef] = &[
    ConnectorDef {
        id: "feishu",
        name: "飞书",
        group: "channel",
        summary: "飞书群自定义机器人（Webhook 出站）或企业自建应用（长连接入站 + 交互卡片回调）。",
        modes: &["webhook", "app_credentials"],
        default_mode: "webhook",
        capabilities: &["outbound", "inbound", "card_callback", "url_buttons"],
        scopes: &[
            "im:message：以机器人身份收发消息",
            "im:message.group_msg：接收群内消息事件（仅群聊）",
            "card.action.trigger：接收交互卡片按钮回调",
            "不申请通讯录、文档、日历权限",
        ],
        supported: true,
        unsupported_reason: "",
        alternatives: &[],
        guide: "路径 A（群机器人 Webhook）：打开飞书群 → 设置 → 群机器人 → 添加自定义机器人 → 复制 Webhook 地址（可选开启签名校验复制密钥）→ 粘贴并测试。注意：只能出站，收不到群消息，卡片按钮只能是打开链接。\n路径 B（企业自建应用）：飞书开放平台创建自建应用并发布 → 添加机器人能力并开通 im:message / im:message.group_msg / card.action.trigger → 事件与回调选择「长连接」，订阅 im.message.receive_v1 与 card.action.trigger → 填 App ID / App Secret / Verification Token → 运行事件接收 sidecar（yuheng-feishu.exe）→ 测试交互卡片。",
        docs_url: "https://open.feishu.cn/document/",
        sidecar_required: true,
        fields: FIELDS_FEISHU,
    },
    ConnectorDef {
        id: "wecom",
        name: "企业微信",
        group: "channel",
        summary: "群机器人 Webhook 出站；自建应用回调需可信域名/桥接（首版不直接启用）。",
        modes: &["webhook", "app_credentials"],
        default_mode: "webhook",
        capabilities: &["outbound"],
        scopes: &["群机器人 Webhook：仅出站发消息", "自建应用回调需可信域名/公网桥接（首版仅标注，不提供假开关）"],
        supported: true,
        unsupported_reason: "",
        alternatives: &[],
        guide: "群机器人（推荐）：企业微信群 → 添加群机器人 → 复制 Webhook 地址 → 粘贴并测试。仅出站。自建应用回调需要可信域名或公网桥接，首版不直接启用，请用群机器人或「通用 Webhook + 自建桥」。",
        docs_url: "https://developer.work.weixin.qq.com/document/",
        sidecar_required: false,
        fields: FIELDS_WECOM,
    },
    ConnectorDef {
        id: "douyin",
        name: "抖音",
        group: "channel",
        summary: "不支持直接授权：无个人机器人/卡片 API；仅提供通知转发与替代方案。",
        modes: &["none"],
        default_mode: "none",
        capabilities: &[],
        scopes: &[
            "不支持直接授权：抖音没有面向个人账号的机器人/卡片/消息 API",
            "不做逆向、扫码自动化或个人账号爬取",
        ],
        supported: false,
        unsupported_reason: "抖音没有面向个人账号的机器人/卡片/消息 API，玉衡不做逆向、扫码自动化或爬取，因此不提供直接授权。",
        alternatives: &[
            "通用 Webhook 通知转发（可接 ntfy / Bark 或你自建的桥）",
            "复制分享链接/文本摘要到抖音",
        ],
        guide: "抖音不支持直接授权。可选替代：① 在玉衡里连接「通用 Webhook」，把通知转发到你的自建桥/通知服务；② 使用分享链接/文本摘要手动发送。",
        docs_url: "",
        sidecar_required: false,
        fields: &[],
    },
    ConnectorDef {
        id: "webhook",
        name: "通用 Webhook",
        group: "channel",
        summary: "URL + HMAC 签名 + 文本/JSON 模板，可对接自建桥（含 ntfy/Bark）。",
        modes: &["webhook"],
        default_mode: "webhook",
        capabilities: &["outbound", "inbound"],
        scopes: &["只向指定 URL 发送消息（带 HMAC 签名）", "可接收带签名的入站事件（POST /connectors/webhook/webhook）"],
        supported: true,
        unsupported_reason: "",
        alternatives: &[],
        guide: "填写接收地址（http/https）与共享密钥。玉衡 POST JSON（默认含 title/body/at），请求头带 X-Yuheng-Timestamp 与 X-Yuheng-Signature = sha256=HMAC-SHA256(secret, \"<ts>.<body>\")。入站事件用同一密钥验签，发到 /connectors/webhook/webhook。",
        docs_url: "",
        sidecar_required: false,
        fields: FIELDS_WEBHOOK,
    },
    ConnectorDef {
        id: "email",
        name: "邮件",
        group: "channel",
        summary: "SMTP 出站发信（服务器/账号/授权码，授权码走 DPAPI）。",
        modes: &["smtp"],
        default_mode: "smtp",
        capabilities: &["outbound"],
        scopes: &["SMTP 出站发信（服务器 / 账号 / 授权码）", "不收信（IMAP 不在首版）"],
        supported: true,
        unsupported_reason: "",
        alternatives: &[],
        guide: "填写 SMTP 服务器、端口、加密方式（465 用 ssl，587 用 starttls）、账号与授权码（不是登录密码）、发件人与收件人。测试会发一封测试邮件。",
        docs_url: "",
        sidecar_required: false,
        fields: FIELDS_EMAIL,
    },
    ConnectorDef {
        id: "local",
        name: "本机收件箱",
        group: "channel",
        summary: "应用内收件箱/通知中心，离线可用，默认内置。",
        modes: &["none"],
        default_mode: "none",
        capabilities: &["outbound"],
        scopes: &["写入本机应用内收件箱（.yuheng/team/inbox/local），离线可用"],
        supported: true,
        unsupported_reason: "",
        alternatives: &[],
        guide: "无需凭证；连接后测试消息会写入本机收件箱文件，不联网。",
        docs_url: "",
        sidecar_required: false,
        fields: &[],
    },
    ConnectorDef {
        id: "oauth",
        name: "通用 OAuth2（PKCE）",
        group: "extension",
        summary: "扩展适配位：随机 state + PKCE + 短时窗回调，供后续用户身份授权连接器复用。",
        modes: &["oauth2_pkce"],
        default_mode: "oauth2_pkce",
        capabilities: &["outbound"],
        scopes: &["由你配置的 OAuth2 授权地址与只读 scope"],
        supported: true,
        unsupported_reason: "",
        alternatives: &[],
        guide: "通用 OAuth2（PKCE）适配位：填写授权地址、Token 地址、Client ID 与只读 scope。connect 会返回带随机 state 与 PKCE code_challenge 的授权链接；回调需带匹配且未过期的 state 与 code。飞书首版不申请用户 OAuth，走 App 凭证。",
        docs_url: "",
        sidecar_required: false,
        fields: FIELDS_OAUTH,
    },
    ConnectorDef {
        id: "pricing.lcsc",
        name: "立创 / LCSC",
        group: "pricing",
        summary: "电子件只读价格 / MOQ / 交期（开放平台 API Key，自备资质）。",
        modes: &["api_key"],
        default_mode: "api_key",
        capabilities: &["search", "price", "moq", "lead_time"],
        scopes: &["只读：商品搜索 / 价格 / 起订量 / 交期", "不申请订单、支付、账户权限"],
        supported: true,
        unsupported_reason: "",
        alternatives: &[],
        guide: "1) 向立创商城开放平台申请 API Key（需开发者/企业资质，以平台最新要求为准）；2) 在开放平台文档中找到商品搜索/价格只读接口地址；3) 填入 API Key 与接口地址并测试查一个料号。玉衡只发只读查询，不写爬虫、不做自动下单/支付。",
        docs_url: "https://www.szlcsc.com/",
        sidecar_required: false,
        fields: FIELDS_PRICING_KEY,
    },
    ConnectorDef {
        id: "pricing.1688",
        name: "1688 开放平台",
        group: "pricing",
        summary: "通用件只读价格 / MOQ / 交期（AppKey/AppSecret，需开发者/企业资质）。",
        modes: &["app_credentials"],
        default_mode: "app_credentials",
        capabilities: &["search", "price", "moq", "lead_time"],
        scopes: &["只读：商品搜索 / 价格 / 起订量 / 交期", "不申请订单、支付、账户权限", "需 1688 开放平台开发者/企业资质"],
        supported: true,
        unsupported_reason: "",
        alternatives: &[],
        guide: "1) 注册 1688 开放平台开发者并申请应用（需企业/开发者资质，以平台审核为准）；2) 获取 AppKey / AppSecret 与商品只读接口；3) 填入并测试。若平台签名规则不同，可把接口地址指向你自建的适配网关（pricing.provider@1：POST JSON {q}，返回 {items:[…]}）。不做自动下单/支付/爬取。",
        docs_url: "https://open.1688.com/",
        sidecar_required: false,
        fields: FIELDS_PRICING_APP,
    },
    ConnectorDef {
        id: "pricing.jd",
        name: "京东开放平台",
        group: "pricing",
        summary: "只读价格 / MOQ / 交期（AppKey/AppSecret，需 ISV/商家资质）。",
        modes: &["app_credentials"],
        default_mode: "app_credentials",
        capabilities: &["search", "price", "moq", "lead_time"],
        scopes: &["只读：商品搜索 / 价格 / 起订量 / 交期", "不申请订单、支付、账户权限", "需京东开放平台 ISV/商家资质"],
        supported: true,
        unsupported_reason: "",
        alternatives: &[],
        guide: "1) 注册京东开放平台 ISV/商家并申请应用；2) 获取 AppKey / AppSecret 与商品只读接口；3) 填入并测试；如签名规则不同可指向自建适配网关。不做自动下单/支付/爬取。",
        docs_url: "https://open.jd.com/",
        sidecar_required: false,
        fields: FIELDS_PRICING_APP,
    },
    ConnectorDef {
        id: "pricing.http",
        name: "通用 HTTP 价目源",
        group: "pricing",
        summary: "对接自建价格服务或 mock 源：POST {q} → {items:[…]}，可选 Bearer Key。",
        modes: &["api_key"],
        default_mode: "api_key",
        capabilities: &["search", "price", "moq", "lead_time"],
        scopes: &["只读：向你的价目源发送型号查询", "不自动下单 / 支付"],
        supported: true,
        unsupported_reason: "",
        alternatives: &[],
        guide: "填写只读 HTTP 价目源地址（POST JSON {q}，返回 {items:[{mpn,name,price,currency,moq,lead_time_days,url,supplier,sku}]}）；需要鉴权时填 API Key（Bearer）。可接本地 mock 源做验证。",
        docs_url: "",
        sidecar_required: false,
        fields: FIELDS_PRICING_HTTP,
    },
    ConnectorDef {
        id: "pricing.csv",
        name: "CSV 价目表",
        group: "pricing",
        summary: "本地 CSV 价目表（无需授权，不联网），按型号/关键词匹配。",
        modes: &["none"],
        default_mode: "none",
        capabilities: &["search", "price", "moq", "lead_time"],
        scopes: &["只读：读取本地 CSV 价目表，不联网", "不自动下单 / 支付"],
        supported: true,
        unsupported_reason: "",
        alternatives: &[],
        guide: "把价目表整理成 CSV（列：mpn,name,price,currency,moq,lead_time_days,url,supplier,sku），填相对项目根的路径；完全本地，不发网络请求。",
        docs_url: "",
        sidecar_required: false,
        fields: FIELDS_PRICING_CSV,
    },
];

pub fn all() -> &'static [ConnectorDef] {
    CONNECTORS
}

pub fn find(id: &str) -> Option<&'static ConnectorDef> {
    CONNECTORS.iter().find(|c| c.id == id)
}

pub fn mode_label(def: &ConnectorDef, mode: &str) -> String {
    match (def.id, mode) {
        ("feishu", "webhook") => "群自定义机器人 Webhook（仅出站，URL 按钮）".into(),
        ("feishu", "app_credentials") => "企业自建应用 + 长连接 sidecar（入站与按钮回调）".into(),
        ("wecom", "webhook") => "群机器人 Webhook（仅出站）".into(),
        ("wecom", "app_credentials") => "自建应用（需可信域名/桥接，首版不启用）".into(),
        ("email", "smtp") => "SMTP 出站".into(),
        ("webhook", "webhook") => "HTTP Webhook + HMAC 签名".into(),
        ("local", "none") => "应用内收件箱（离线）".into(),
        ("oauth", "oauth2_pkce") => "OAuth2 授权码 + PKCE".into(),
        ("pricing.csv", "none") => "本地 CSV 价目表".into(),
        (_, "api_key") => "API Key".into(),
        (_, "app_credentials") => "AppKey / AppSecret".into(),
        (_, "none") => "无需授权".into(),
        _ => mode.to_string(),
    }
}

/// 当前 mode 对应的 `auth_mode` 契约值。
pub fn auth_mode_of(def: &ConnectorDef, mode: &str) -> &'static str {
    match (def.id, mode) {
        ("feishu" | "wecom" | "webhook", "webhook") => "webhook",
        ("feishu" | "wecom", "app_credentials") => "app_credentials",
        ("email", "smtp") => "smtp",
        ("oauth", _) => "oauth2_pkce",
        ("local", _) => "none",
        ("pricing.lcsc", _) => "api_key",
        ("pricing.1688" | "pricing.jd", _) => "app_credentials",
        ("pricing.http", _) => "api_key",
        ("pricing.csv", _) => "none",
        (_, "api_key") => "api_key",
        (_, "app_credentials") => "app_credentials",
        (_, "oauth2_pkce") => "oauth2_pkce",
        _ => "none",
    }
}

pub fn field_for(def: &ConnectorDef, mode: &str, name: &str) -> Option<&'static FieldDef> {
    def.fields
        .iter()
        .find(|f| f.name == name && (f.mode.is_empty() || f.mode == mode))
}

/// 某个 mode 下生效的字段（含通用字段）。
pub fn fields_for_mode(def: &ConnectorDef, mode: &str) -> Vec<&'static FieldDef> {
    def.fields
        .iter()
        .filter(|f| f.mode.is_empty() || f.mode == mode)
        .collect()
}

pub fn capabilities_map(def: &ConnectorDef, mode: &str) -> Vec<(String, bool)> {
    let has = |k: &str| def.capabilities.contains(&k);
    let app = mode == "app_credentials";
    match def.id {
        "feishu" => vec![
            ("outbound".into(), true),
            ("inbound".into(), app),
            ("card_callback".into(), app),
            ("url_buttons".into(), !app),
        ],
        "wecom" => vec![("outbound".into(), true), ("inbound".into(), false), ("card_callback".into(), false)],
        "douyin" => vec![
            ("outbound".into(), false),
            ("inbound".into(), false),
            ("card_callback".into(), false),
        ],
        _ => vec![
            ("outbound".into(), has("outbound")),
            ("inbound".into(), has("inbound")),
            ("card_callback".into(), has("card_callback")),
            ("search".into(), has("search")),
            ("price".into(), has("price")),
            ("moq".into(), has("moq")),
            ("lead_time".into(), has("lead_time")),
        ],
    }
}

pub fn def_json(def: &ConnectorDef) -> Json {
    let mut o = Json::obj();
    o.set("id", Json::Str(def.id.into()));
    o.set("name", Json::Str(def.name.into()));
    o.set("group", Json::Str(def.group.into()));
    o.set("summary", Json::Str(def.summary.into()));
    o.set("supported", Json::Bool(def.supported));
    o.set("unsupported_reason", Json::Str(def.unsupported_reason.into()));
    o.set(
        "alternatives",
        Json::Arr(def.alternatives.iter().map(|s| Json::Str(s.to_string())).collect()),
    );
    o.set("guide", Json::Str(def.guide.into()));
    o.set("docs_url", Json::Str(def.docs_url.into()));
    o.set("sidecar_required", Json::Bool(def.sidecar_required));
    o.set(
        "scopes",
        Json::Arr(def.scopes.iter().map(|s| Json::Str(s.to_string())).collect()),
    );
    let mut modes = Vec::new();
    for m in def.modes {
        let mut mo = Json::obj();
        mo.set("id", Json::Str((*m).to_string()));
        mo.set("label", Json::Str(mode_label(def, m)));
        mo.set("auth_mode", Json::Str(auth_mode_of(def, m).to_string()));
        modes.push(mo);
    }
    o.set("modes", Json::Arr(modes));
    o.set("default_mode", Json::Str(def.default_mode.into()));

    let mut caps = Json::obj();
    let cm = capabilities_map(def, def.default_mode);
    for (k, v) in &cm {
        caps.set(k, Json::Bool(*v));
    }
    o.set("capabilities", caps);
    let mut tags = Vec::new();
    for (k, v) in &cm {
        if *v {
            let label = match k.as_str() {
                "outbound" => "出站",
                "inbound" => "入站",
                "card_callback" => "卡片回调",
                "url_buttons" => "URL 按钮",
                "search" => "搜索",
                "price" => "价格",
                "moq" => "起订量",
                "lead_time" => "交期",
                _ => k.as_str(),
            };
            if !tags.iter().any(|t| t == label) {
                tags.push(label.to_string());
            }
        }
    }
    o.set(
        "capability_tags",
        Json::Arr(tags.into_iter().map(Json::Str).collect()),
    );

    let mut fields = Vec::new();
    for f in def.fields {
        let mut fo = Json::obj();
        fo.set("name", Json::Str(f.name.into()));
        fo.set("label", Json::Str(f.label.into()));
        fo.set("kind", Json::Str(f.kind.into()));
        fo.set("secret", Json::Bool(f.secret));
        fo.set("required", Json::Bool(f.required));
        fo.set("mode", Json::Str(f.mode.into()));
        fo.set("default", Json::Str(f.default.into()));
        fo.set("placeholder", Json::Str(f.placeholder.into()));
        fo.set("help", Json::Str(f.help.into()));
        fields.push(fo);
    }
    o.set("fields", Json::Arr(fields));
    o
}

/// 平台能力矩阵（UI 通道中心与 `docs/平台能力矩阵.md` 同源）。
pub fn matrix_json() -> Json {
    let rows = vec![
        ("feishu", "飞书", "Webhook 出站 + 自建应用长连接", "出站 / 入站（自建应用）/ 交互卡片回调（自建应用）/ URL 按钮（Webhook）", "Webhook 仅出站、无按钮回调；自建应用入站/回调需 sidecar", "完整支持"),
        ("wecom", "企业微信", "群机器人 Webhook 出站；自建应用需可信域名/桥接", "出站", "自建应用回调门槛高，首版不启用（仅标注）", "群机器人 Webhook"),
        ("douyin", "抖音", "仅通知转发（通用 Webhook / 自建桥 / 分享链接）", "无直接能力", "没有个人机器人/卡片/消息 API；不做逆向、扫码自动化、爬取", "不支持直接授权"),
        ("webhook", "通用 Webhook", "URL + HMAC 签名 + 模板；可接入站", "出站 / 入站", "需对方按签名口径校验", "支持"),
        ("email", "邮件", "SMTP 出站", "出站", "不收信（IMAP 不在首版）", "支持出站"),
        ("local", "本机收件箱", "应用内收件箱/通知中心", "出站（本机）", "仅本机可见", "默认内置"),
    ];
    let mut arr = Vec::new();
    for (id, name, can, caps, cannot, strategy) in rows {
        let mut o = Json::obj();
        o.set("id", Json::Str(id.into()));
        o.set("name", Json::Str(name.into()));
        o.set("can", Json::Str(can.into()));
        o.set("capabilities", Json::Str(caps.into()));
        o.set("cannot", Json::Str(cannot.into()));
        o.set("strategy", Json::Str(strategy.into()));
        arr.push(o);
    }
    Json::Arr(arr)
}
