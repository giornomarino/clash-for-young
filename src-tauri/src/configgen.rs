//! 根据 订阅节点 + 内置规则模板 + 用户选择 生成 mihomo 配置。

use crate::settings::{CustomRule, Settings};
use crate::sites::Site;
use crate::subscription::Parsed;
use std::collections::HashMap;
use serde_yaml::{Mapping, Value};

pub const GROUP_DEFAULT: &str = "默认地区";
pub const GROUP_FASTEST: &str = "自动选择";
/// 科研版：稳定线路。第一次测速选出最快的节点后就一直用它，只有它不通时才换，
/// 适合 Google Scholar（频繁换 IP 容易触发人机验证）和下载大文件（中途换节点会断）
pub const GROUP_STABLE: &str = "稳定线路";
/// 稳定线路换节点的门槛：别的节点要快这么多毫秒才换，实际上等于不换
const STABLE_TOLERANCE: u64 = 3000;
pub const LEVEL_PENALTY_MS: u64 = 200;
pub fn test_url() -> String {
    std::env::var("CFY_TEST_URL").ok().filter(|url| !url.is_empty()).unwrap_or_else(|| TEST_URL.into())
}
const TEST_URL: &str = "https://www.gstatic.com/generate_204";

/// 内网地址：始终直连
const PRIVATE_CIDRS: &[&str] =
    &["127.0.0.0/8", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10", "169.254.0.0/16", "224.0.0.0/4"];

pub struct GenInput<'a> {
    pub settings: &'a Settings,
    pub parsed: &'a Parsed,
    pub sites: &'a [Site],
    /// 地理数据文件是否就绪（GeoSite.dat 和 geoip.metadb）
    pub geo_ready: bool,
    /// 开启 TUN（已开启且内核有权限时才为真）
    pub tun: bool,
}

pub struct GenOutput {
    pub yaml: String,
    /// 走向已不存在（比如订阅更新后节点没了），改走默认地区的条目
    pub fallbacks: Vec<String>,
    pub picks: Vec<PickGroup>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PickGroup {
    pub name: String,
    /// 组内节点，级别低的排前面（内核刚启动、还没测速时用第一个）
    pub nodes: Vec<String>,
    /// 节点名 → 级别（只有 1、2 级；没写的是 0 级）
    pub levels: HashMap<String, u8>,
    /// 换节点的门槛（毫秒）
    pub tolerance: u64,
    /// 有规则直接指向这个分组（默认地区选了它的情况在运行时另外判断）
    pub used: bool,
}

impl PickGroup {
    pub fn level(&self, node: &str) -> u8 {
        self.levels.get(node).copied().unwrap_or(0)
    }
}

/// 把界面里的走向翻译成配置里的名字。None 表示“跟随默认”，不用写规则。
pub fn resolve_target(target: &str, parsed: &Parsed) -> Result<Option<String>, ()> {
    let t = target.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let name = match t {
        "fastest" => GROUP_FASTEST.to_string(),
        "default" => GROUP_DEFAULT.to_string(),
        "stable" if crate::edition::is_research() => GROUP_STABLE.to_string(),
        "DIRECT" | "REJECT" => t.to_string(),
        _ => {
            if let Some(r) = t.strip_prefix("region:") {
                if parsed.regions.iter().any(|x| x.name == r) {
                    r.to_string()
                } else {
                    return Err(());
                }
            } else if let Some(n) = t.strip_prefix("node:") {
                if parsed.node_names().iter().any(|x| x == n) {
                    n.to_string()
                } else {
                    return Err(());
                }
            } else {
                return Err(());
            }
        }
    };
    Ok(Some(name))
}

pub fn route_target(target: &str, parsed: &Parsed) -> Result<Option<String>, ()> {
    resolve_target(target, parsed).map(|resolved| resolved.map(|name| {
        if target.trim().starts_with("node:") { node_group_name(&name, parsed) } else { name }
    }))
}

pub(crate) fn node_group_name(node: &str, parsed: &Parsed) -> String {
    let mut group = format!("CFY·节点·{}", urlencoding::encode(node));
    while parsed.proxies.iter().any(|p| p.get("name").and_then(Value::as_str) == Some(group.as_str()))
        || parsed.regions.iter().any(|r| r.name == group)
    {
        group.push('~');
    }
    group
}

fn s(v: &str) -> Value {
    Value::from(v)
}

fn map(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Mapping::new();
    for (k, v) in pairs {
        m.insert(s(k), v);
    }
    Value::Mapping(m)
}

fn seq(items: Vec<String>) -> Value {
    Value::Sequence(items.into_iter().map(Value::from).collect())
}

/// 规则值里不能有逗号、换行，否则会破坏规则格式
fn clean_value(v: &str) -> Option<String> {
    let v = v.trim().trim_start_matches("*.").trim_start_matches('.').to_string();
    if v.is_empty() || v.contains(',') || v.contains('\n') || v.contains(' ') {
        None
    } else {
        Some(v)
    }
}

pub fn rule_line(rule: &CustomRule, target_name: &str) -> Option<String> {
    let v = clean_value(&rule.value)?;
    Some(match rule.kind.as_str() {
        "domain" => format!("DOMAIN,{v},{target_name}"),
        "keyword" => format!("DOMAIN-KEYWORD,{v},{target_name}"),
        "ipcidr" => {
            let kind = if v.contains(':') { "IP-CIDR6" } else { "IP-CIDR" };
            let v = if v.contains('/') {
                v
            } else if v.contains(':') {
                format!("{v}/128")
            } else {
                format!("{v}/32")
            };
            format!("{kind},{v},{target_name},no-resolve")
        }
        _ => format!("DOMAIN-SUFFIX,{v},{target_name}"),
    })
}

pub fn generate(input: &GenInput) -> GenOutput {
    let st = input.settings;
    let parsed = input.parsed;
    let mut fallbacks = vec![];
    let all_nodes = parsed.node_names();
    let region_names: Vec<String> = parsed.regions.iter().map(|r| r.name.clone()).collect();

    let classes = crate::picker::classify(parsed);
    let mut candidates: Vec<String> = all_nodes.clone();
    candidates.sort_by_key(|name| crate::picker::is_experimental(&classes, name));
    let mut picks: Vec<PickGroup> = vec![];
    let mut groups: Vec<Value> = vec![];

    let default_name = match route_target(&st.default_target, parsed) {
        Ok(Some(n)) if n != GROUP_DEFAULT => n,
        Ok(_) => GROUP_FASTEST.to_string(),
        Err(()) => {
            fallbacks.push(crate::tr!("默认地区（{}）", "Default region ({})", display_target(&st.default_target)));
            GROUP_FASTEST.to_string()
        }
    };
    let mut default_members = vec![GROUP_FASTEST.to_string()];
    default_members.extend(region_names.iter().cloned());
    default_members.push("DIRECT".into());
    default_members.retain(|name| name != &default_name);
    default_members.insert(0, default_name.clone());
    groups.push(select_group(GROUP_DEFAULT, &default_members));

    let explicit_targets = std::iter::once(st.default_target.as_str())
        .chain(st.custom_rules.iter().map(|rule| rule.target.as_str()))
        .chain(input.sites.iter().map(|site| crate::sites::choice_of(st, site)));
    let mut explicit = std::collections::BTreeMap::new();
    for target in explicit_targets {
        if let Some(node) = target.trim().strip_prefix("node:").filter(|node| all_nodes.iter().any(|n| n == node)) {
            explicit.insert(node_group_name(node, parsed), node.to_string());
        }
    }
    let mut policy = |name: &str, mut primary: Vec<String>, tolerance: u64| {
        primary.sort_by_key(|node| crate::picker::is_experimental(&classes, node));
        let pick = if let Some(existing) = picks.iter_mut().find(|p| p.name == name) {
            existing.nodes.sort_by_key(|node| crate::picker::is_experimental(&classes, node));
            existing
        } else {
            picks.push(PickGroup { name: name.into(), nodes: primary, tolerance, ..Default::default() });
            picks.last_mut().unwrap()
        };
        // 如果首选分组只有实验节点，初始出口也尽量先用常规节点。
        let mut members = pick.nodes.clone();
        members.extend(candidates.iter().filter(|node| !pick.nodes.contains(node)).cloned());
        if tolerance != u64::MAX {
            members.sort_by_key(|node| crate::picker::is_experimental(&classes, node));
        }
        groups.push(select_group(name, &members));
    };
    policy(GROUP_FASTEST, all_nodes.clone(), 50);
    if crate::edition::is_research() {
        policy(GROUP_STABLE, stable_nodes(st, parsed), STABLE_TOLERANCE);
    }
    for region in &parsed.regions {
        policy(&region.name, region.nodes.clone(), 50);
    }
    for (group, node) in explicit {
        policy(&group, vec![node], u64::MAX);
    }

    // ── 规则 ──
    let mut rules: Vec<String> = vec![];
    let global = st.global_mode;

    // 拦截 QUIC（UDP 443），强制浏览器和客户端回退到 TCP (HTTP/2)：
    // 必须放在自定义规则和网站规则之前，否则为 X/YouTube 等站点选了指定地区后，
    // DOMAIN-SUFFIX 会先命中并把 QUIC 流量送进节点的 UDP 转发，导致图片和视频加载缓慢。
    rules.push("AND,((NETWORK,UDP),(DST-PORT,443)),REJECT".into());

    // 校园网：学校订阅的数据库和出版社直连，用学校的 IP 认证下载全文
    let campus = campus_active(st);

    // 全局模式：跳过自定义规则、网站选择和国内直连，除内网外全部走默认地区
    if !global {
        // 1. 自定义规则（用户排好的顺序）
        for r in &st.custom_rules {
            match route_target(&r.target, parsed) {
                Ok(Some(t)) => rules.extend(rule_line(r, &t)),
                Ok(None) => rules.extend(rule_line(r, GROUP_DEFAULT)),
                Err(()) => {
                    fallbacks.push(crate::tr!("自定义规则 {}", "Custom rule {}", r.value));
                    rules.extend(rule_line(r, GROUP_DEFAULT));
                }
            }
        }

        // 2. 校园网直连（优先于网站页的选择）
        if campus {
            for site in input.sites.iter().filter(|s| s.campus) {
                for d in site.domains.iter().filter_map(|d| clean_value(d)) {
                    rules.push(format!("DOMAIN-SUFFIX,{d},DIRECT"));
                }
            }
        }

        // 3. 网站页的选择（没选过的用网站的默认走向）
        for site in input.sites {
            if campus && site.campus {
                continue;
            }
            let choice = crate::sites::choice_of(st, site);
            if choice.is_empty() {
                continue;
            }
            let t = match route_target(choice, parsed) {
                Ok(Some(t)) => t,
                Ok(None) => continue,
                Err(()) => {
                    fallbacks.push(site.name.clone());
                    GROUP_DEFAULT.to_string()
                }
            };
            for d in &site.domains {
                if let Some(d) = clean_value(d) {
                    rules.push(format!("DOMAIN-SUFFIX,{d},{t}"));
                }
            }
        }
    }

    // 4. 内置：内网直连；规则模式下国内也直连，其余走默认地区
    rules.push("DOMAIN-SUFFIX,local,DIRECT".into());
    rules.push("DOMAIN-SUFFIX,localhost,DIRECT".into());
    for c in PRIVATE_CIDRS {
        rules.push(format!("IP-CIDR,{c},DIRECT,no-resolve"));
    }
    rules.push("IP-CIDR6,::1/128,DIRECT,no-resolve".into());
    rules.push("IP-CIDR6,fe80::/10,DIRECT,no-resolve".into());
    if input.geo_ready && !global {
        rules.push("GEOSITE,cn,DIRECT".into());
        // no-resolve：只对直接用 IP 的连接判断，不为了判断规则去本地解析外网域名
        // （本地解析会把访问的网站暴露给本地 DNS，也会拖慢每个新连接）
        rules.push("GEOIP,CN,DIRECT,no-resolve".into());
    }
    rules.push(format!("MATCH,{GROUP_DEFAULT}"));
    for pick in &mut picks {
        pick.used = rules.iter().any(|rule| rule.split(',').skip(1).any(|part| part == pick.name));
    }

    // ── 整体 ──
    // DNS：
    // - 国内网站用国内 DNS（直连），其他网站用国外 DNS 并且经过代理（respect-rules），
    //   不会把访问的国外网站泄漏给本地网络，也能拿到离节点近的 IP
    // - 增强模式用 fake-ip：程序拿到的是假 IP，真实解析交给节点完成
    let cn_dns = vec!["https://223.5.5.5/dns-query".to_string(), "https://1.12.12.12/dns-query".to_string()];
    let mut policy = Mapping::new();
    policy.insert(s("+.lan"), Value::from("system"));
    policy.insert(s("+.local"), Value::from("system"));
    // 全局模式下国内网站也经节点访问，用国外 DNS 解析才能拿到离节点近的地址
    if input.geo_ready && !global {
        policy.insert(s("geosite:cn,private"), seq(cn_dns.clone()));
    }
    // 校园网直连的网站用电脑自己的 DNS（校园网的 DNS）解析，拿到适合直连的地址
    if campus && !global {
        for site in input.sites.iter().filter(|s| s.campus) {
            for d in site.domains.iter().filter_map(|d| clean_value(d)) {
                policy.insert(s(&format!("+.{d}")), Value::from("system"));
            }
        }
    }
    let dns = map(vec![
        ("enable", Value::from(true)),
        ("ipv6", Value::from(false)),
        ("enhanced-mode", s(if input.tun { "fake-ip" } else { "redir-host" })),
        ("fake-ip-range", s("198.18.0.1/16")),
        (
            "fake-ip-filter",
            seq(vec![
                "+.lan".into(),
                "+.local".into(),
                "+.msftconnecttest.com".into(),
                "+.msftncsi.com".into(),
                "time.*.com".into(),
                "+.ntp.org".into(),
                "+.stun.*.*".into(),
                "+.stun.*.*.*".into(),
                "localhost.ptlogin2.qq.com".into(),
            ]),
        ),
        ("respect-rules", Value::from(true)),
        ("default-nameserver", seq(vec!["223.5.5.5".into(), "119.29.29.29".into()])),
        ("nameserver", seq(vec!["https://1.1.1.1/dns-query".into(), "https://8.8.8.8/dns-query".into()])),
        ("nameserver-policy", Value::Mapping(policy)),
        // 解析节点服务器地址用（直连）
        ("proxy-server-nameserver", seq(cn_dns)),
    ]);
    let geox = map(vec![
        ("geoip", s("https://testingcf.jsdelivr.net/gh/MetaCubeX/meta-rules-dat@release/geoip.dat")),
        ("geosite", s("https://testingcf.jsdelivr.net/gh/MetaCubeX/meta-rules-dat@release/geosite.dat")),
        ("mmdb", s("https://testingcf.jsdelivr.net/gh/MetaCubeX/meta-rules-dat@release/country-lite.mmdb")),
    ]);
    // store-fake-ip：内核重启后假 IP 和域名的对应关系不变，浏览器缓存的假 IP 还能用
    let profile = map(vec![("store-selected", Value::from(false)), ("store-fake-ip", Value::from(true))]);
    let tun = map(vec![
        ("enable", Value::from(input.tun)),
        ("stack", s("mixed")),
        // 默认 9000（巨型帧）在 macOS utun 上加载大图/视频流容易触发分片重传、拖慢速度，
        // 显式设为标准以太网 MTU 1500
        ("mtu", Value::from(1500)),
        ("auto-route", Value::from(true)),
        ("auto-detect-interface", Value::from(true)),
        // 严格路由：防止路由器局域网 DNS（如 192.168.0.1）绕过 utun 导致 DNS 污染/泄漏
        ("strict-route", Value::from(true)),
        ("dns-hijack", seq(vec!["any:53".into(), "tcp://any:53".into()])),
    ]);

    // 所有节点都允许转发 UDP：很多订阅默认写 udp: false，但服务器其实支持。
    // 增强模式下 WebRTC、游戏、语音通话走 UDP，开了才能经节点出去（WebRTC 显示的是节点 IP）；
    // 服务器真不支持也只是这些 UDP 连接失败，和关着一样，不会泄漏真实 IP。
    let valid_group_names: std::collections::HashSet<String> = groups
        .iter()
        .filter_map(|g| g.get("name").and_then(Value::as_str).map(String::from))
        .collect();
    let proxies: Vec<Value> = parsed
        .proxies
        .iter()
        .cloned()
        .map(|mut p| {
            p.remove("experimental");
            p.insert(s("udp"), Value::from(true));
            normalize_proxy_mapping(&mut p);
            if let Some(name) = p.get("name").and_then(Value::as_str).map(String::from) {
                if let Some(dialer) = st.dialer_proxies.get(&name).map(|v| v.trim()).filter(|v| !v.is_empty()) {
                    if dialer != name
                        && (all_nodes.iter().any(|n| n == dialer) || valid_group_names.contains(dialer))
                    {
                        p.insert(s("dialer-proxy"), s(dialer));
                    } else {
                        fallbacks.push(crate::tr!(
                            "链式代理 {} → {}",
                            "Chained proxy {} → {}",
                            name,
                            dialer
                        ));
                    }
                }
            }
            Value::Mapping(p)
        })
        .collect();
    let root = map(vec![
        ("mixed-port", Value::from(st.mixed_port)),
        ("allow-lan", Value::from(false)),
        ("bind-address", s("127.0.0.1")),
        ("mode", s("rule")),
        ("log-level", s("warning")),
        // 增强模式下打开：否则 IPv6 流量不进虚拟网卡、直接走本地网络，
        // 网页（包括 WebRTC）能看到你的真实 IPv6 地址。DNS 仍不返回 IPv6 地址，正常上网走 IPv4。
        ("ipv6", Value::from(input.tun)),
        ("unified-delay", Value::from(true)),
        ("tcp-concurrent", Value::from(true)),
        // 不按程序分流，关掉进程查找：每个新连接都查进程会明显拖慢速度
        ("find-process-mode", s("off")),
        ("external-controller", Value::from(format!("127.0.0.1:{}", st.controller_port))),
        ("secret", Value::from(st.secret.clone())),
        ("geo-auto-update", Value::from(false)),
        ("geox-url", geox),
        ("profile", profile),
        ("dns", dns),
        ("tun", tun),
        // 域名嗅探：兜底纠正被本地/局域网 DNS 污染的 IP 连接，并让按域名分流规则对裸 IP 连接生效
        ("sniffer", sniffer()),
        ("proxies", Value::Sequence(proxies)),
        ("proxy-groups", Value::Sequence(groups)),
        ("rules", seq(rules)),
    ]);
    let raw_yaml = serde_yaml::to_string(&root).unwrap_or_default();
    let yaml = format!(
        "# 由 {} 自动生成，每次修改设置都会覆盖。请不要手动编辑。\n{}",
        crate::edition::name(),
        quote_sensitive_yaml_fields(&raw_yaml)
    );
    GenOutput { yaml, fallbacks, picks }
}

/// 域名嗅探配置：从 TLS / HTTP / QUIC 握手中提取真实域名并覆盖目标地址，
/// 防止程序拿到被污染的 IP 后连错服务器，同时让站点分流规则生效。
fn sniffer() -> Value {
    let ports = |list: &[&str]| map(vec![("ports", seq(list.iter().map(|p| p.to_string()).collect()))]);
    let http = map(vec![
        ("ports", seq(vec!["80".into(), "8080-8880".into()])),
        ("override-destination", Value::from(true)),
    ]);
    map(vec![
        ("enable", Value::from(true)),
        ("force-dns-mapping", Value::from(true)),
        ("parse-pure-ip", Value::from(true)),
        ("override-destination", Value::from(true)),
        (
            "sniff",
            map(vec![
                ("HTTP", http),
                ("TLS", ports(&["443", "8443"])),
                ("QUIC", ports(&["443", "8443"])),
            ]),
        ),
        // 这些连接嗅探出来的名字不是真域名，或者嗅探会出问题
        ("skip-domain", seq(vec!["Mijia Cloud".into(), "+.push.apple.com".into()])),
    ])
}

/// 强制保持为字符串类型的 YAML 敏感字段名
const SENSITIVE_STRING_KEYS: &[&str] = &[
    "short-id",
    "uuid",
    "password",
    "public-key",
    "name",
    "secret",
    "obfs-password",
    "encryption",
    "dialer-proxy",
    "mldsa65-verify",
];

fn force_string_field(m: &mut Mapping, key: &str) {
    let k = Value::from(key);
    if let Some(v) = m.get_mut(&k) {
        match v {
            Value::String(_) => {}
            Value::Number(n) => *v = Value::String(n.to_string()),
            Value::Bool(b) => *v = Value::String(b.to_string()),
            Value::Null => *v = Value::String(String::new()),
            _ => {}
        }
    }
}

/// 无损规范化单个 proxy：保留所有未知字段与嵌套对象，
/// 仅对敏感字符串字段做强类型保护，并为缺少 client-fingerprint 的 Reality 节点补全 chrome。
pub fn normalize_proxy_mapping(p: &mut Mapping) {
    for key in ["name", "uuid", "password", "obfs-password", "encryption", "dialer-proxy", "servername", "sni"] {
        force_string_field(p, key);
    }
    let has_reality = if let Some(Value::Mapping(ro)) = p.get_mut(&Value::from("reality-opts")) {
        force_string_field(ro, "short-id");
        force_string_field(ro, "public-key");
        force_string_field(ro, "mldsa65-verify");
        if !ro.contains_key(&Value::from("support-x25519mlkem768")) {
            ro.insert(s("support-x25519mlkem768"), Value::Bool(true));
        }
        true
    } else {
        false
    };
    if has_reality {
        let missing_fp = p
            .get("client-fingerprint")
            .and_then(Value::as_str)
            .map(|v| v.trim().is_empty())
            .unwrap_or(true);
        if missing_fp {
            p.insert(s("client-fingerprint"), s("chrome"));
        }
    }
}

/// 对序列化后的 YAML 文本中敏感字段强制使用双引号输出，
/// 防止如 `0123`、`1e23`、`e3` 等十六进制 `short-id` 或特殊字符串被去引号或误解析为数值。
pub fn quote_sensitive_yaml_fields(yaml: &str) -> String {
    let mut out = String::with_capacity(yaml.len() + 256);
    for line in yaml.split_inclusive('\n') {
        let (body, nl) = match line.strip_suffix('\n') {
            Some(b) => (b, "\n"),
            None => (line, ""),
        };
        if let Some(quoted) = maybe_quote_line(body) {
            out.push_str(&quoted);
        } else {
            out.push_str(body);
        }
        out.push_str(nl);
    }
    out
}

fn maybe_quote_line(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let indent_len = line.len() - trimmed.len();
    let (prefix_end, rest) = if let Some(after_dash) = trimmed.strip_prefix("- ") {
        (indent_len + 2, after_dash)
    } else {
        (indent_len, trimmed)
    };
    let colon_pos = rest.find(':')?;
    let key = rest[..colon_pos].trim();
    if !SENSITIVE_STRING_KEYS.contains(&key) {
        return None;
    }
    let after_colon = &rest[colon_pos + 1..];
    if !after_colon.is_empty() && !after_colon.starts_with(' ') {
        return None;
    }
    let val_raw = after_colon.trim();
    if matches!(val_raw, "|" | ">" | "|-" | ">-" | "|+" | ">+")
        || val_raw.starts_with('{')
        || val_raw.starts_with('[')
    {
        return None;
    }
    let text = if val_raw.is_empty() {
        String::new()
    } else if (val_raw.starts_with('"') && val_raw.ends_with('"'))
        || (val_raw.starts_with('\'') && val_raw.ends_with('\''))
    {
        match serde_yaml::from_str::<Value>(val_raw) {
            Ok(Value::String(s)) => s,
            _ => val_raw[1..val_raw.len() - 1].to_string(),
        }
    } else {
        val_raw.to_string()
    };
    let quoted = serde_json::to_string(&text).ok()?;
    Some(format!("{}{key}: {quoted}", &line[..prefix_end]))
}

fn select_group(name: &str, nodes: &[String]) -> Value {
    map(vec![("name", s(name)), ("type", s("select")), ("proxies", seq(nodes.to_vec()))])
}

/// 校园网直连是否生效（只有科研版有这个开关）
pub fn campus_active(st: &Settings) -> bool {
    crate::edition::is_research() && st.campus_mode
}

/// 稳定线路用哪些节点：跟着首页的默认地区走（选了某个分组就用这个分组的节点）
pub fn stable_nodes(st: &Settings, parsed: &Parsed) -> Vec<String> {
    let all = parsed.node_names();
    let t = st.default_target.trim();
    if let Some(r) = t.strip_prefix("region:") {
        if let Some(region) = parsed.regions.iter().find(|x| x.name == r) {
            if !region.nodes.is_empty() {
                return region.nodes.clone();
            }
        }
    } else if let Some(n) = t.strip_prefix("node:") {
        if all.iter().any(|x| x == n) {
            return vec![n.to_string()];
        }
    }
    all
}

pub fn display_target(t: &str) -> String {
    match t {
        "" => crate::tr!("自动", "Auto"),
        "fastest" => crate::tr!("自动（最快）", "Auto (fastest)"),
        "default" => crate::tr!("默认地区", "Default region"),
        "stable" => crate::tr!("稳定线路", "Stable line"),
        "DIRECT" => crate::tr!("直连", "Direct"),
        "REJECT" => crate::tr!("拦截", "Block"),
        _ => t.strip_prefix("region:").or_else(|| t.strip_prefix("node:")).unwrap_or(t).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subscription::{default_groups, parse};

    fn sample() -> Parsed {
        let mut defs = default_groups();
        for (id, name) in [("hk", "香港"), ("jp", "日本")] {
            defs.push(crate::settings::NodeGroup {
                id: id.into(),
                name: name.into(),
                keywords: vec![name.into()],
                nodes: vec![],
            });
        }
        defs.retain(|g| g.id != "us" && g.id != "tw");
        parse(
            r#"
proxies:
  - {name: "香港 01", type: ss, server: a.com, port: 1, cipher: aes-128-gcm, password: x}
  - {name: "日本 01", type: ss, server: b.com, port: 1, cipher: aes-128-gcm, password: x}
  - {name: "Mars", type: ss, server: c.com, port: 1, cipher: aes-128-gcm, password: x}
"#,
            &defs,
        )
        .unwrap()
    }

    #[test]
    fn rules_order_and_targets() {
        let _fixture = crate::edition::young_desktop_fixture();
        let parsed = sample();
        let mut st = Settings::default();
        st.site_choices.insert("discord".into(), "region:日本".into());
        st.site_choices.insert("google".into(), "node:香港 01".into());
        st.site_choices.insert("netflix".into(), "region:美国".into()); // 没有美国节点
        st.custom_rules.push(CustomRule { kind: "keyword".into(), value: "openai".into(), target: "DIRECT".into() });
        let sites = crate::sites::catalog(&st);
        let out = generate(&GenInput { settings: &st, parsed: &parsed, sites: &sites, geo_ready: true, tun: false });
        let v: Value = serde_yaml::from_str(&out.yaml).unwrap();
        let rules: Vec<String> =
            v["rules"].as_sequence().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
        assert_eq!(rules[0], "AND,((NETWORK,UDP),(DST-PORT,443)),REJECT");
        assert_eq!(rules[1], "DOMAIN-KEYWORD,openai,DIRECT");
        assert!(rules.contains(&"DOMAIN-SUFFIX,discordapp.net,日本".to_string()));
        assert!(rules.contains(&format!("DOMAIN-SUFFIX,gstatic.com,{}", node_group_name("香港 01", &parsed))));
        assert!(rules.contains(&"DOMAIN-SUFFIX,netflix.com,默认地区".to_string()));
        assert_eq!(rules.last().unwrap(), "MATCH,默认地区");
        assert!(out.fallbacks.contains(&"Netflix".to_string()));
        let groups = v["proxy-groups"].as_sequence().unwrap();
        let names: Vec<&str> = groups.iter().map(|g| g["name"].as_str().unwrap()).collect();
        let fixed = node_group_name("香港 01", &parsed);
        assert_eq!(names, ["默认地区", "自动选择", "香港", "日本", "其他", &fixed]);
        let pinned = groups.last().unwrap();
        assert_eq!(pinned["type"].as_str(), Some("select"));
        assert_eq!(pinned["proxies"][0].as_str(), Some("香港 01"));
        assert!(pinned["proxies"].as_sequence().unwrap().iter().any(|n| n.as_str() == Some("日本 01")));
        assert_eq!(groups[0]["proxies"][0].as_str().unwrap(), "自动选择");
    }

    #[test]
    fn default_target_first() {
        let _fixture = crate::edition::young_desktop_fixture();
        let parsed = sample();
        let mut st = Settings::default();
        st.default_target = "region:日本".into();
        let out = generate(&GenInput { settings: &st, parsed: &parsed, sites: &[], geo_ready: false, tun: true });
        let v: Value = serde_yaml::from_str(&out.yaml).unwrap();
        assert_eq!(v["proxy-groups"][0]["proxies"][0].as_str().unwrap(), "日本");
        assert!(!out.yaml.contains("GEOSITE"));
        assert_eq!(v["tun"]["enable"].as_bool(), Some(true));
        assert_eq!(v["tun"]["mtu"].as_u64(), Some(1500));
        assert_eq!(v["tun"]["strict-route"].as_bool(), Some(true));
        assert_eq!(v["sniffer"]["enable"].as_bool(), Some(true));
        assert_eq!(v["sniffer"]["force-dns-mapping"].as_bool(), Some(true));
        assert_eq!(v["sniffer"]["parse-pure-ip"].as_bool(), Some(true));
        assert_eq!(v["sniffer"]["override-destination"].as_bool(), Some(true));
        let hijack: Vec<&str> = v["tun"]["dns-hijack"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap())
            .collect();
        assert_eq!(hijack, vec!["any:53", "tcp://any:53"]);
        assert_eq!(v["dns"]["enhanced-mode"].as_str(), Some("fake-ip"));
        // 增强模式接管 IPv6，防止 IPv6 / WebRTC 泄漏；DNS 不返回 IPv6 地址
        assert_eq!(v["ipv6"].as_bool(), Some(true));
        assert_eq!(v["dns"]["ipv6"].as_bool(), Some(false));
        if let Ok(p) = std::env::var("CFY_DUMP_TUN") {
            std::fs::write(p, &out.yaml).unwrap();
        }
    }

    #[test]
    fn dns_no_leak() {
        let _fixture = crate::edition::young_desktop_fixture();
        let parsed = sample();
        let st = Settings::default();
        let out = generate(&GenInput { settings: &st, parsed: &parsed, sites: &[], geo_ready: true, tun: false });
        let v: Value = serde_yaml::from_str(&out.yaml).unwrap();
        // 国外网站的 DNS 走代理，国内网站用国内 DNS
        assert_eq!(v["dns"]["respect-rules"].as_bool(), Some(true));
        assert!(v["dns"]["nameserver"][0].as_str().unwrap().contains("1.1.1.1"));
        assert!(v["dns"]["nameserver-policy"]["geosite:cn,private"].is_sequence());
        assert!(out.yaml.contains("GEOIP,CN,DIRECT,no-resolve"));
        assert!(!out.yaml.contains("doh.pub"));
        assert_eq!(v["find-process-mode"].as_str(), Some("off"));
        assert!(v["proxies"].as_sequence().unwrap().iter().all(|p| p["udp"].as_bool() == Some(true)));
    }

    #[test]
    fn global_mode_rules() {
        let parsed = sample();
        let mut st = Settings::default();
        st.global_mode = true;
        st.site_choices.insert("discord".into(), "region:日本".into());
        st.custom_rules.push(CustomRule { kind: "keyword".into(), value: "openai".into(), target: "DIRECT".into() });
        let sites = crate::sites::catalog(&st);
        let out = generate(&GenInput { settings: &st, parsed: &parsed, sites: &sites, geo_ready: true, tun: true });
        let v: Value = serde_yaml::from_str(&out.yaml).unwrap();
        let rules: Vec<String> =
            v["rules"].as_sequence().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
        // 内网仍直连，QUIC 照样拦，其余全部走默认地区
        assert!(rules.contains(&"IP-CIDR,192.168.0.0/16,DIRECT,no-resolve".to_string()));
        assert!(rules.contains(&"AND,((NETWORK,UDP),(DST-PORT,443)),REJECT".to_string()));
        assert_eq!(rules.last().unwrap(), "MATCH,默认地区");
        assert!(!rules
            .iter()
            .any(|r| r.contains("GEOSITE") || r.contains("GEOIP") || r.contains("openai") || r.contains("discord")));
        assert!(v["dns"]["nameserver-policy"]["geosite:cn,private"].is_null());
        assert_eq!(v["mode"].as_str(), Some("rule"));
        if let Ok(p) = std::env::var("CFY_DUMP_GLOBAL") {
            std::fs::write(p, &out.yaml).unwrap();
        }
    }

    /// 科研版：稳定线路、默认走向、校园网直连。会切换全局的软件版本，单独运行：
    /// cargo test research_ -- --ignored --test-threads=1
    #[test]
    #[ignore]
    fn research_config() {
        crate::edition::set_research_for_test(Some(true));
        let parsed = sample();
        let mut st = Settings::default();
        st.default_target = "region:日本".into();
        st.site_choices.insert("arxiv".into(), "".into()); // 用户把 arXiv 改成了“自动”
        let sites = crate::sites::catalog(&st);
        let out = generate(&GenInput { settings: &st, parsed: &parsed, sites: &sites, geo_ready: true, tun: false });
        let v: Value = serde_yaml::from_str(&out.yaml).unwrap();
        let groups = v["proxy-groups"].as_sequence().unwrap();
        let stable = groups.iter().find(|g| g["name"].as_str() == Some(GROUP_STABLE)).expect("稳定线路");
        assert_eq!(stable["proxies"][0].as_str(), Some("日本 01"), "跟着默认地区（日本）");
        assert_eq!(out.picks.iter().find(|p| p.name == GROUP_STABLE).unwrap().tolerance, STABLE_TOLERANCE);
        let rules: Vec<String> =
            v["rules"].as_sequence().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
        let pos = |r: &str| rules.iter().position(|x| x == r).unwrap_or_else(|| panic!("缺少 {r}"));
        // 默认走稳定线路；Scholar 排在 Google 前面
        assert!(pos("DOMAIN-SUFFIX,scholar.google.com,稳定线路") < rules.len());
        assert!(rules.contains(&"DOMAIN-SUFFIX,huggingface.co,稳定线路".to_string()));
        assert!(!rules.iter().any(|r| r.contains("arxiv.org")), "改成自动后不再单独写规则");
        // 校园网关闭：出版社没有直连规则
        assert!(!rules.iter().any(|r| r.contains("sciencedirect.com")));

        st.campus_mode = true;
        st.site_choices.insert("elsevier".into(), "region:日本".into()); // 校园网直连优先于用户的选择
        let out = generate(&GenInput { settings: &st, parsed: &parsed, sites: &sites, geo_ready: true, tun: false });
        let v: Value = serde_yaml::from_str(&out.yaml).unwrap();
        let rules: Vec<String> =
            v["rules"].as_sequence().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
        assert!(rules.contains(&"DOMAIN-SUFFIX,sciencedirect.com,DIRECT".to_string()));
        assert!(rules.contains(&"DOMAIN-SUFFIX,ieee.org,DIRECT".to_string()));
        assert!(!rules.iter().any(|r| r == "DOMAIN-SUFFIX,sciencedirect.com,日本"));
        assert!(rules.contains(&"DOMAIN-SUFFIX,scholar.google.com,稳定线路".to_string()), "Scholar 仍走代理");
        assert_eq!(v["dns"]["nameserver-policy"]["+.sciencedirect.com"].as_str(), Some("system"));
        if let Ok(p) = std::env::var("CFY_DUMP_RESEARCH") {
            std::fs::write(p, &out.yaml).unwrap();
        }

        // 全局模式：校园网直连也暂停
        st.global_mode = true;
        let out = generate(&GenInput { settings: &st, parsed: &parsed, sites: &sites, geo_ready: true, tun: false });
        assert!(!out.yaml.contains("sciencedirect.com,DIRECT"));
        crate::edition::set_research_for_test(None);
    }

    #[test]
    fn young_has_no_research_parts() {
        let _fixture = crate::edition::young_desktop_fixture();
        let parsed = sample();
        let mut st = Settings::default();
        st.campus_mode = true;
        let sites = crate::sites::catalog(&st);
        let out = generate(&GenInput { settings: &st, parsed: &parsed, sites: &sites, geo_ready: true, tun: false });
        assert!(!out.yaml.contains(GROUP_STABLE));
        assert!(!out.yaml.contains(",DIRECT\n- DOMAIN-SUFFIX,sciencedirect"));
        assert!(resolve_target("stable", &parsed).is_err());
    }

    #[test]
    fn ip_rules() {
        let r = CustomRule { kind: "ipcidr".into(), value: "1.2.3.4".into(), target: "DIRECT".into() };
        assert_eq!(rule_line(&r, "DIRECT").unwrap(), "IP-CIDR,1.2.3.4/32,DIRECT,no-resolve");
        let bad = CustomRule { kind: "suffix".into(), value: "a,b".into(), target: "DIRECT".into() };
        assert!(rule_line(&bad, "DIRECT").is_none());
    }

    #[test]
    fn yaml_quoting_reality_fallback_and_dialer_proxy_roundtrip() {
        let _fixture = crate::edition::young_desktop_fixture();
        let sub = r#"
proxies:
  - name: "🇺🇸 US-vultr-reality"
    type: vless
    server: 137.220.37.153
    port: 443
    uuid: 5dfb7457-31a1-4be8-a417-b546d5bcfd69
    network: tcp
    tls: true
    flow: xtls-rprx-vision
    servername: www.apple.com
    reality-opts:
      public-key: ulpevDy9KJTj1GqvXT7EtIOPFIn1d1u9m58SyFpEjjU
      short-id: "1e23"
    smux:
      enabled: true
  - name: "🇺🇸 US-shortid-octal"
    type: vless
    server: 1.2.3.4
    port: 443
    uuid: 11111111-1111-1111-1111-111111111111
    tls: true
    client-fingerprint: safari
    reality-opts:
      public-key: ulpevDy9KJTj1GqvXT7EtIOPFIn1d1u9m58SyFpEjjU
      short-id: "0012"
  - name: "🇺🇸 US-relay"
    type: hysteria2
    server: 5.6.7.8
    port: 443
    password: "007"
    obfs: salamander
    obfs-password: "1e5"
"#;
        let parsed = parse(sub, &default_groups()).unwrap();
        let mut st = Settings::default();
        st.dialer_proxies.insert("🇺🇸 US-vultr-reality".into(), "🇺🇸 US-relay".into());
        let out = generate(&GenInput { settings: &st, parsed: &parsed, sites: &[], geo_ready: false, tun: false });

        assert!(out.yaml.contains("short-id: \"1e23\""), "yaml:\n{}", out.yaml);
        assert!(out.yaml.contains("short-id: \"0012\""), "yaml:\n{}", out.yaml);
        assert!(out.yaml.contains("password: \"007\""), "yaml:\n{}", out.yaml);
        assert!(out.yaml.contains("obfs-password: \"1e5\""), "yaml:\n{}", out.yaml);
        assert!(out.yaml.contains("dialer-proxy: \"🇺🇸 US-relay\""), "yaml:\n{}", out.yaml);

        let v: Value = serde_yaml::from_str(&out.yaml).unwrap();
        let proxies = v["proxies"].as_sequence().unwrap();
        let p0 = &proxies[0];
        assert_eq!(p0["name"].as_str(), Some("🇺🇸 US-vultr-reality"));
        assert_eq!(p0["client-fingerprint"].as_str(), Some("chrome"));
        assert_eq!(p0["flow"].as_str(), Some("xtls-rprx-vision"));
        assert_eq!(p0["reality-opts"]["short-id"].as_str(), Some("1e23"));
        assert_eq!(p0["reality-opts"]["support-x25519mlkem768"].as_bool(), Some(true));
        assert_eq!(p0["smux"]["enabled"].as_bool(), Some(true));
        assert_eq!(p0["dialer-proxy"].as_str(), Some("🇺🇸 US-relay"));

        let p1 = &proxies[1];
        assert_eq!(p1["client-fingerprint"].as_str(), Some("safari"));
        assert_eq!(p1["reality-opts"]["short-id"].as_str(), Some("0012"));

        let p2 = &proxies[2];
        assert_eq!(p2["password"].as_str(), Some("007"));
        assert_eq!(p2["obfs-password"].as_str(), Some("1e5"));

        if let Ok(bin) = std::env::var("CFY_MIHOMO") {
            let dir = std::env::temp_dir().join(format!("cfy-reality-t-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let cfg_path = dir.join("config.yaml");
            std::fs::write(&cfg_path, &out.yaml).unwrap();
            let o = std::process::Command::new(&bin)
                .args(["-t", "-d"])
                .arg(&dir)
                .arg("-f")
                .arg(&cfg_path)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&o.stdout).to_string() + &String::from_utf8_lossy(&o.stderr);
            assert!(o.status.success() && text.contains("test is successful"), "{text}");
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
