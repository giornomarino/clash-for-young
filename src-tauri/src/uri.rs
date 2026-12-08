//! 通用代理分享链接（URI）与 Base64 订阅解析器。
//! 支持：vless://、hysteria2:// / hy2://、trojan://、ss://、vmess://、tuic://，
//! 以及 3x-ui 等面板导出的 Base64 编码节点列表，统一转换为 mihomo 标准 proxies Mapping。

use serde_yaml::{Mapping, Value};
use std::collections::HashMap;

/// 支持的分享链接协议头
const SCHEMES: &[&str] = &[
    "vless://",
    "hysteria2://",
    "hy2://",
    "trojan://",
    "ss://",
    "vmess://",
    "tuic://",
];

/// 判断文本中是否包含任意支持的代理分享链接
pub fn contains_share_uri(text: &str) -> bool {
    text.lines().any(|line| {
        let l = line.trim();
        let lower = l.to_ascii_lowercase();
        SCHEMES.iter().any(|s| lower.starts_with(s))
    })
}

/// 容错的 percent-decode：
/// - 合法的 `%XX` 十六进制字节会被解码；
/// - 非法 `%`（如 `50%`、`%ZZ`）按原样保留，绝不报错；
/// - 未转义的 UTF-8 字符（如国旗 Emoji `🇺🇸`、中文、空格）原样保留。
pub fn lossy_percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 容错 Base64 解码：支持标准字符集（+/）、URL-Safe（-_）、忽略空白字符、自动补齐 `=` padding。
pub fn decode_base64_tolerant(input: &str) -> Option<Vec<u8>> {
    let mut clean: Vec<u8> = Vec::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' | b'=' => clean.push(b),
            b'-' => clean.push(b'+'),
            b'_' => clean.push(b'/'),
            _ => return None,
        }
    }
    if clean.is_empty() {
        return None;
    }
    while clean.len() % 4 != 0 {
        clean.push(b'=');
    }
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks_exact(4) {
        let v0 = b64_val(chunk[0])?;
        let v1 = b64_val(chunk[1])?;
        out.push((v0 << 2) | (v1 >> 4));
        if chunk[2] != b'=' {
            let v2 = b64_val(chunk[2])?;
            out.push((v1 << 4) | (v2 >> 2));
            if chunk[3] != b'=' {
                let v3 = b64_val(chunk[3])?;
                out.push((v2 << 6) | v3);
            }
        }
    }
    Some(out)
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// 尝试将 Base64 文本解码为 UTF-8 字符串
pub fn decode_base64_utf8(input: &str) -> Option<String> {
    let bytes = decode_base64_tolerant(input)?;
    String::from_utf8(bytes).ok()
}

/// 从多行文本中解析所有支持的代理分享链接；忽略空行与无法识别的注释行。
pub fn parse_uris(text: &str) -> Vec<Mapping> {
    let mut out = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Ok(m) = parse_uri(l) {
            out.push(m);
        }
    }
    out
}

/// 解析单条代理分享链接为 mihomo proxy Mapping
pub fn parse_uri(line: &str) -> Result<Mapping, String> {
    let raw = line.trim();
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("vless://") {
        parse_vless(raw)
    } else if lower.starts_with("hysteria2://") || lower.starts_with("hy2://") {
        parse_hysteria2(raw)
    } else if lower.starts_with("trojan://") {
        parse_trojan(raw)
    } else if lower.starts_with("ss://") {
        parse_ss(raw)
    } else if lower.starts_with("vmess://") {
        parse_vmess(raw)
    } else if lower.starts_with("tuic://") {
        parse_tuic(raw)
    } else {
        Err("Unsupported proxy URI scheme".into())
    }
}

/// 先剥离 `#fragment`（避免未转义 Emoji、空格、非法百分号影响 URL 解析）
fn split_fragment(raw: &str) -> (&str, Option<String>) {
    match raw.find('#') {
        Some(idx) => {
            let frag = lossy_percent_decode(&raw[idx + 1..]).trim().to_string();
            (&raw[..idx], (!frag.is_empty()).then_some(frag))
        }
        None => (raw, None),
    }
}

/// 解析 query 参数为小写 key → 容错解码后的 value
fn parse_query_map(u: &url::Url) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(q) = u.query() {
        for pair in q.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = match pair.split_once('=') {
                Some((k, v)) => (k, v),
                None => (pair, ""),
            };
            let k = lossy_percent_decode(k).trim().to_ascii_lowercase();
            let v = lossy_percent_decode(v);
            if !k.is_empty() {
                map.insert(k, v);
            }
        }
    }
    map
}

fn q_nonempty<'a>(q: &'a HashMap<String, String>, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(v) = q.get(*k) {
            let t = v.trim();
            if !t.is_empty() {
                return Some(t);
            }
        }
    }
    None
}

fn q_bool(q: &HashMap<String, String>, keys: &[&str]) -> bool {
    q_nonempty(q, keys)
        .map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

fn clean_host(u: &url::Url) -> Result<String, String> {
    let h = u.host_str().ok_or_else(|| "Missing host".to_string())?;
    Ok(h.trim_start_matches('[').trim_end_matches(']').to_string())
}

fn s(v: &str) -> Value {
    Value::String(v.to_string())
}

fn insert_transport(
    m: &mut Mapping,
    network: &str,
    path: Option<&str>,
    host: Option<&str>,
    service_name: Option<&str>,
) {
    let net = network.trim().to_ascii_lowercase();
    let net = if net.is_empty() { "tcp" } else { net.as_str() };
    m.insert(s("network"), s(net));
    match net {
        "ws" | "httpupgrade" => {
            let mut opts = Mapping::new();
            if let Some(p) = path {
                if !p.is_empty() {
                    opts.insert(s("path"), s(p));
                }
            }
            if let Some(h) = host {
                if !h.is_empty() {
                    let mut headers = Mapping::new();
                    headers.insert(s("Host"), s(h));
                    opts.insert(s("headers"), Value::Mapping(headers));
                }
            }
            if net == "httpupgrade" {
                opts.insert(s("v2ray-http-upgrade"), Value::Bool(true));
            }
            if !opts.is_empty() {
                m.insert(s("ws-opts"), Value::Mapping(opts));
            }
        }
        "grpc" => {
            let mut opts = Mapping::new();
            if let Some(sn) = service_name.or(path) {
                if !sn.is_empty() {
                    opts.insert(s("grpc-service-name"), s(sn));
                }
            }
            if !opts.is_empty() {
                m.insert(s("grpc-opts"), Value::Mapping(opts));
            }
        }
        "h2" => {
            let mut opts = Mapping::new();
            if let Some(p) = path {
                if !p.is_empty() {
                    opts.insert(s("path"), s(p));
                }
            }
            if let Some(h) = host {
                if !h.is_empty() {
                    opts.insert(
                        s("host"),
                        Value::Sequence(h.split(',').map(|x| s(x.trim())).collect()),
                    );
                }
            }
            if !opts.is_empty() {
                m.insert(s("h2-opts"), Value::Mapping(opts));
            }
        }
        "http" => {
            let mut opts = Mapping::new();
            if let Some(p) = path {
                if !p.is_empty() {
                    opts.insert(
                        s("path"),
                        Value::Sequence(p.split(',').map(|x| s(x.trim())).collect()),
                    );
                }
            }
            if let Some(h) = host {
                if !h.is_empty() {
                    let mut headers = Mapping::new();
                    headers.insert(
                        s("Host"),
                        Value::Sequence(h.split(',').map(|x| s(x.trim())).collect()),
                    );
                    opts.insert(s("headers"), Value::Mapping(headers));
                }
            }
            if !opts.is_empty() {
                m.insert(s("http-opts"), Value::Mapping(opts));
            }
        }
        _ => {}
    }
}

/// 解析 vless://uuid@host:port?params#name
fn parse_vless(raw: &str) -> Result<Mapping, String> {
    let (base, frag) = split_fragment(raw);
    let u = url::Url::parse(base).map_err(|e| format!("Invalid vless URI: {e}"))?;
    let server = clean_host(&u)?;
    let port = u.port().unwrap_or(443);
    let uuid = lossy_percent_decode(u.username());
    if uuid.is_empty() {
        return Err("Missing VLESS UUID".into());
    }
    let q = parse_query_map(&u);
    let name = frag.unwrap_or_else(|| format!("VLESS {server}:{port}"));

    let mut m = Mapping::new();
    m.insert(s("name"), s(&name));
    m.insert(s("type"), s("vless"));
    m.insert(s("server"), s(&server));
    m.insert(s("port"), Value::from(port));
    m.insert(s("uuid"), s(&uuid));
    m.insert(s("udp"), Value::Bool(true));

    let net = q_nonempty(&q, &["type"]).unwrap_or("tcp");
    insert_transport(
        &mut m,
        net,
        q_nonempty(&q, &["path"]),
        q_nonempty(&q, &["host"]),
        q_nonempty(&q, &["servicename", "service-name"]),
    );

    let security = q_nonempty(&q, &["security"])
        .unwrap_or("")
        .to_ascii_lowercase();
    if security == "reality" {
        m.insert(s("tls"), Value::Bool(true));
        let mut ro = Mapping::new();
        if let Some(pbk) = q_nonempty(&q, &["pbk", "public-key"]) {
            ro.insert(s("public-key"), s(pbk));
        }
        // short-id 强制字符串，空值也保留 ""
        let sid = q.get("sid").or_else(|| q.get("short-id")).map(String::as_str).unwrap_or("");
        ro.insert(s("short-id"), s(sid));
        if let Some(pqv) = q_nonempty(&q, &["pqv"]) {
            ro.insert(s("mldsa65-verify"), s(pqv));
        }
        // Xray v26.9.8+ / v26.11+ 要求 REALITY 握手携带 X25519MLKEM768；
        // 默认开启（除非链接显式传 support-x25519mlkem768=false / 0）
        let mlkem = match q_nonempty(&q, &["support-x25519mlkem768", "support_x25519mlkem768", "x25519mlkem768"]) {
            Some(v) => !matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "no"),
            None => true,
        };
        ro.insert(s("support-x25519mlkem768"), Value::Bool(mlkem));
        m.insert(s("reality-opts"), Value::Mapping(ro));
        let fp = q_nonempty(&q, &["fp", "client-fingerprint"]).unwrap_or("chrome");
        m.insert(s("client-fingerprint"), s(fp));
    } else if security == "tls" {
        m.insert(s("tls"), Value::Bool(true));
        if let Some(fp) = q_nonempty(&q, &["fp", "client-fingerprint"]) {
            m.insert(s("client-fingerprint"), s(fp));
        }
    }

    if let Some(sni) = q_nonempty(&q, &["sni", "servername"]) {
        m.insert(s("servername"), s(sni));
    }
    if let Some(flow) = q_nonempty(&q, &["flow"]) {
        m.insert(s("flow"), s(flow));
    }
    if let Some(enc) = q_nonempty(&q, &["encryption"]) {
        if !enc.eq_ignore_ascii_case("none") {
            m.insert(s("encryption"), s(enc));
        }
    }
    if let Some(pe) = q_nonempty(&q, &["packetencoding", "packet-encoding"]) {
        m.insert(s("packet-encoding"), s(pe));
    }
    if let Some(alpn) = q_nonempty(&q, &["alpn"]) {
        let list: Vec<Value> = alpn.split(',').map(|x| x.trim()).filter(|x| !x.is_empty()).map(s).collect();
        if !list.is_empty() {
            m.insert(s("alpn"), Value::Sequence(list));
        }
    }
    if q_bool(&q, &["allowinsecure", "insecure", "skip-cert-verify"]) {
        m.insert(s("skip-cert-verify"), Value::Bool(true));
    }
    Ok(m)
}

/// 解析 hysteria2:// / hy2://
fn parse_hysteria2(raw: &str) -> Result<Mapping, String> {
    let (base, frag) = split_fragment(raw);
    let normalized = if base.len() >= 6 && base[..6].eq_ignore_ascii_case("hy2://") {
        format!("hysteria2://{}", &base[6..])
    } else {
        base.to_string()
    };
    let u = url::Url::parse(&normalized).map_err(|e| format!("Invalid hysteria2 URI: {e}"))?;
    let server = clean_host(&u)?;
    let port = u.port().unwrap_or(443);
    let password = match u.password() {
        Some(p) => format!("{}:{}", lossy_percent_decode(u.username()), lossy_percent_decode(p)),
        None => lossy_percent_decode(u.username()),
    };
    let q = parse_query_map(&u);
    let name = frag.unwrap_or_else(|| format!("Hysteria2 {server}:{port}"));

    let mut m = Mapping::new();
    m.insert(s("name"), s(&name));
    m.insert(s("type"), s("hysteria2"));
    m.insert(s("server"), s(&server));
    m.insert(s("port"), Value::from(port));
    m.insert(s("password"), s(&password));

    if let Some(sni) = q_nonempty(&q, &["sni", "peer"]) {
        m.insert(s("sni"), s(sni));
    }
    if q_bool(&q, &["insecure", "allowinsecure", "skip-cert-verify"]) {
        m.insert(s("skip-cert-verify"), Value::Bool(true));
    }
    if let Some(obfs) = q_nonempty(&q, &["obfs"]) {
        if !obfs.eq_ignore_ascii_case("none") {
            m.insert(s("obfs"), s(obfs));
            if let Some(obfs_pw) = q_nonempty(&q, &["obfs-password"]) {
                m.insert(s("obfs-password"), s(obfs_pw));
            }
        }
    }
    if let Some(pin) = q_nonempty(&q, &["pinsha256", "fingerprint"]) {
        m.insert(s("fingerprint"), s(pin));
    }
    if let Some(mport) = q_nonempty(&q, &["mport", "ports"]) {
        m.insert(s("ports"), s(mport));
    }
    if let Some(alpn) = q_nonempty(&q, &["alpn"]) {
        let list: Vec<Value> = alpn.split(',').map(|x| x.trim()).filter(|x| !x.is_empty()).map(s).collect();
        if !list.is_empty() {
            m.insert(s("alpn"), Value::Sequence(list));
        }
    }
    Ok(m)
}

/// 解析 trojan://
fn parse_trojan(raw: &str) -> Result<Mapping, String> {
    let (base, frag) = split_fragment(raw);
    let u = url::Url::parse(base).map_err(|e| format!("Invalid trojan URI: {e}"))?;
    let server = clean_host(&u)?;
    let port = u.port().unwrap_or(443);
    let password = match u.password() {
        Some(p) => format!("{}:{}", lossy_percent_decode(u.username()), lossy_percent_decode(p)),
        None => lossy_percent_decode(u.username()),
    };
    if password.is_empty() {
        return Err("Missing Trojan password".into());
    }
    let q = parse_query_map(&u);
    let name = frag.unwrap_or_else(|| format!("Trojan {server}:{port}"));

    let mut m = Mapping::new();
    m.insert(s("name"), s(&name));
    m.insert(s("type"), s("trojan"));
    m.insert(s("server"), s(&server));
    m.insert(s("port"), Value::from(port));
    m.insert(s("password"), s(&password));
    m.insert(s("udp"), Value::Bool(true));

    if let Some(sni) = q_nonempty(&q, &["sni", "peer"]) {
        m.insert(s("sni"), s(sni));
    }
    if q_bool(&q, &["allowinsecure", "insecure", "skip-cert-verify"]) {
        m.insert(s("skip-cert-verify"), Value::Bool(true));
    }
    if let Some(fp) = q_nonempty(&q, &["fp", "client-fingerprint"]) {
        m.insert(s("client-fingerprint"), s(fp));
    }
    if let Some(alpn) = q_nonempty(&q, &["alpn"]) {
        let list: Vec<Value> = alpn.split(',').map(|x| x.trim()).filter(|x| !x.is_empty()).map(s).collect();
        if !list.is_empty() {
            m.insert(s("alpn"), Value::Sequence(list));
        }
    }
    if let Some(net) = q_nonempty(&q, &["type"]) {
        if !net.eq_ignore_ascii_case("tcp") {
            insert_transport(
                &mut m,
                net,
                q_nonempty(&q, &["path"]),
                q_nonempty(&q, &["host"]),
                q_nonempty(&q, &["servicename", "service-name"]),
            );
        }
    }
    Ok(m)
}

/// 解析 ss://（兼容 SIP002 与传统整体 Base64 格式）
fn parse_ss(raw: &str) -> Result<Mapping, String> {
    let (base, frag) = split_fragment(raw);
    let rest = &base[5..]; // strip "ss://"
    let (main_part, _query) = match rest.split_once('?') {
        Some((a, b)) => (a, Some(b)),
        None => (rest, None),
    };
    let (cipher, password, server, port) = if let Some((userinfo, hostport)) = main_part.rsplit_once('@') {
        let decoded_userinfo = if userinfo.contains(':') {
            lossy_percent_decode(userinfo)
        } else {
            decode_base64_utf8(userinfo).unwrap_or_else(|| lossy_percent_decode(userinfo))
        };
        let (c, p) = decoded_userinfo
            .split_once(':')
            .ok_or_else(|| "Invalid SS userinfo".to_string())?;
        let (h, pt) = split_host_port(hostport)?;
        (c.to_string(), p.to_string(), h, pt)
    } else {
        // Legacy ss://base64(method:password@host:port)
        let decoded = decode_base64_utf8(main_part).ok_or_else(|| "Invalid legacy SS base64".to_string())?;
        let (userinfo, hostport) = decoded
            .rsplit_once('@')
            .ok_or_else(|| "Invalid legacy SS format".to_string())?;
        let (c, p) = userinfo
            .split_once(':')
            .ok_or_else(|| "Invalid legacy SS userinfo".to_string())?;
        let (h, pt) = split_host_port(hostport)?;
        (c.to_string(), p.to_string(), h, pt)
    };

    let name = frag.unwrap_or_else(|| format!("SS {server}:{port}"));
    let mut m = Mapping::new();
    m.insert(s("name"), s(&name));
    m.insert(s("type"), s("ss"));
    m.insert(s("server"), s(&server));
    m.insert(s("port"), Value::from(port));
    m.insert(s("cipher"), s(&cipher));
    m.insert(s("password"), s(&password));
    m.insert(s("udp"), Value::Bool(true));
    Ok(m)
}

fn split_host_port(hp: &str) -> Result<(String, u16), String> {
    let hp = hp.trim().trim_end_matches('/');
    if let Some(rest) = hp.strip_prefix('[') {
        let (h, p) = rest
            .split_once("]:")
            .ok_or_else(|| "Invalid IPv6 host:port".to_string())?;
        let port = p.parse::<u16>().map_err(|_| "Invalid port".to_string())?;
        Ok((h.to_string(), port))
    } else {
        let (h, p) = hp
            .rsplit_once(':')
            .ok_or_else(|| "Invalid host:port".to_string())?;
        let port = p.parse::<u16>().map_err(|_| "Invalid port".to_string())?;
        Ok((h.to_string(), port))
    }
}

/// 解析 vmess://base64(json)
fn parse_vmess(raw: &str) -> Result<Mapping, String> {
    let (base, frag) = split_fragment(raw);
    let payload = &base[8..]; // strip "vmess://"
    let json_str = decode_base64_utf8(payload).ok_or_else(|| "Invalid VMess base64".to_string())?;
    let v: serde_json::Value =
        serde_json::from_str(&json_str).map_err(|e| format!("Invalid VMess JSON: {e}"))?;
    let jstr = |k: &str| -> String {
        match v.get(k) {
            Some(serde_json::Value::String(s)) => s.trim().to_string(),
            Some(serde_json::Value::Number(n)) => n.to_string(),
            _ => String::new(),
        }
    };
    let server = jstr("add");
    let port: u16 = jstr("port").parse().map_err(|_| "Invalid VMess port".to_string())?;
    let uuid = jstr("id");
    if server.is_empty() || uuid.is_empty() {
        return Err("Missing VMess server or id".into());
    }
    let aid: u64 = jstr("aid").parse().unwrap_or(0);
    let cipher = {
        let c = jstr("scy");
        if c.is_empty() { "auto".to_string() } else { c }
    };
    let ps = jstr("ps");
    let name = if !ps.is_empty() {
        ps
    } else {
        frag.unwrap_or_else(|| format!("VMess {server}:{port}"))
    };

    let mut m = Mapping::new();
    m.insert(s("name"), s(&name));
    m.insert(s("type"), s("vmess"));
    m.insert(s("server"), s(&server));
    m.insert(s("port"), Value::from(port));
    m.insert(s("uuid"), s(&uuid));
    m.insert(s("alterId"), Value::from(aid));
    m.insert(s("cipher"), s(&cipher));
    m.insert(s("udp"), Value::Bool(true));

    let tls = jstr("tls");
    if tls.eq_ignore_ascii_case("tls") {
        m.insert(s("tls"), Value::Bool(true));
        let sni = jstr("sni");
        if !sni.is_empty() {
            m.insert(s("servername"), s(&sni));
        }
        let fp = jstr("fp");
        if !fp.is_empty() {
            m.insert(s("client-fingerprint"), s(&fp));
        }
    }
    let net = jstr("net");
    if !net.is_empty() && !net.eq_ignore_ascii_case("tcp") {
        let path = jstr("path");
        let host = jstr("host");
        insert_transport(
            &mut m,
            &net,
            (!path.is_empty()).then_some(path.as_str()),
            (!host.is_empty()).then_some(host.as_str()),
            (!path.is_empty()).then_some(path.as_str()),
        );
    }
    Ok(m)
}

/// 解析 tuic://uuid:password@host:port?params#name
fn parse_tuic(raw: &str) -> Result<Mapping, String> {
    let (base, frag) = split_fragment(raw);
    let u = url::Url::parse(base).map_err(|e| format!("Invalid tuic URI: {e}"))?;
    let server = clean_host(&u)?;
    let port = u.port().unwrap_or(443);
    let uuid = lossy_percent_decode(u.username());
    let password = u.password().map(lossy_percent_decode).unwrap_or_default();
    if uuid.is_empty() {
        return Err("Missing TUIC UUID".into());
    }
    let q = parse_query_map(&u);
    let name = frag.unwrap_or_else(|| format!("TUIC {server}:{port}"));

    let mut m = Mapping::new();
    m.insert(s("name"), s(&name));
    m.insert(s("type"), s("tuic"));
    m.insert(s("server"), s(&server));
    m.insert(s("port"), Value::from(port));
    m.insert(s("uuid"), s(&uuid));
    m.insert(s("password"), s(&password));

    if let Some(sni) = q_nonempty(&q, &["sni"]) {
        m.insert(s("sni"), s(sni));
    }
    if let Some(cc) = q_nonempty(&q, &["congestion_control", "congestion-controller"]) {
        m.insert(s("congestion-controller"), s(cc));
    }
    if let Some(mode) = q_nonempty(&q, &["udp_relay_mode", "udp-relay-mode"]) {
        m.insert(s("udp-relay-mode"), s(mode));
    }
    if let Some(alpn) = q_nonempty(&q, &["alpn"]) {
        let list: Vec<Value> = alpn.split(',').map(|x| x.trim()).filter(|x| !x.is_empty()).map(s).collect();
        if !list.is_empty() {
            m.insert(s("alpn"), Value::Sequence(list));
        }
    }
    if q_bool(&q, &["disable_sni", "disable-sni"]) {
        m.insert(s("disable-sni"), Value::Bool(true));
    }
    if q_bool(&q, &["reduce_rtt", "reduce-rtt"]) {
        m.insert(s("reduce-rtt"), Value::Bool(true));
    }
    if q_bool(&q, &["allow_insecure", "allowinsecure", "insecure", "skip-cert-verify"]) {
        m.insert(s("skip-cert-verify"), Value::Bool(true));
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vless_reality_with_emoji_and_special_short_ids() {
        let link = "vless://5dfb7457-31a1-4be8-a417-b546d5bcfd69@137.220.37.153:443?type=tcp&security=reality&pbk=ulpevDy9KJTj1GqvXT7EtIOPFIn1d1u9m58SyFpEjjU&fp=chrome&sni=www.apple.com&sid=1e23&flow=xtls-rprx-vision#🇺🇸 US-vultr 50% reality";
        let m = parse_uri(link).unwrap();
        assert_eq!(m.get("name").and_then(Value::as_str), Some("🇺🇸 US-vultr 50% reality"));
        assert_eq!(m.get("type").and_then(Value::as_str), Some("vless"));
        assert_eq!(m.get("server").and_then(Value::as_str), Some("137.220.37.153"));
        assert_eq!(m.get("port").and_then(Value::as_u64), Some(443));
        assert_eq!(m.get("uuid").and_then(Value::as_str), Some("5dfb7457-31a1-4be8-a417-b546d5bcfd69"));
        assert_eq!(m.get("tls").and_then(Value::as_bool), Some(true));
        assert_eq!(m.get("servername").and_then(Value::as_str), Some("www.apple.com"));
        assert_eq!(m.get("client-fingerprint").and_then(Value::as_str), Some("chrome"));
        assert_eq!(m.get("flow").and_then(Value::as_str), Some("xtls-rprx-vision"));
        assert_eq!(m.get("network").and_then(Value::as_str), Some("tcp"));
        let ro = m.get("reality-opts").and_then(Value::as_mapping).unwrap();
        assert_eq!(ro.get("public-key").and_then(Value::as_str), Some("ulpevDy9KJTj1GqvXT7EtIOPFIn1d1u9m58SyFpEjjU"));
        assert_eq!(ro.get("short-id").and_then(Value::as_str), Some("1e23"));
        assert_eq!(ro.get("support-x25519mlkem768").and_then(Value::as_bool), Some(true));

        let link_no_mlkem = "vless://5dfb7457-31a1-4be8-a417-b546d5bcfd69@1.2.3.4:443?security=reality&pbk=abc&sni=example.com&sid=e3&support-x25519mlkem768=false#no-mlkem";
        let m_no = parse_uri(link_no_mlkem).unwrap();
        assert_eq!(m_no["reality-opts"]["support-x25519mlkem768"].as_bool(), Some(false));

        // 缺少 fp 时自动补全 chrome，sid=0012 保持字符串，空 sid 保留 ""
        let link2 = "vless://5dfb7457-31a1-4be8-a417-b546d5bcfd69@1.2.3.4:443?security=reality&pbk=abc&sni=example.com&sid=0012&encryption=mlkem768x25519plus#test";
        let m2 = parse_uri(link2).unwrap();
        assert_eq!(m2.get("client-fingerprint").and_then(Value::as_str), Some("chrome"));
        assert_eq!(m2.get("encryption").and_then(Value::as_str), Some("mlkem768x25519plus"));
        assert_eq!(m2["reality-opts"]["short-id"].as_str(), Some("0012"));

        let link3 = "vless://5dfb7457-31a1-4be8-a417-b546d5bcfd69@1.2.3.4:443?security=reality&pbk=abc&sni=example.com&sid=#empty-sid";
        let m3 = parse_uri(link3).unwrap();
        assert_eq!(m3["reality-opts"]["short-id"].as_str(), Some(""));
    }

    #[test]
    fn vless_ws_grpc_httpupgrade() {
        let ws = parse_uri("vless://u@h.com:443?type=ws&path=%2Fws&host=cdn.h.com&security=tls#ws").unwrap();
        assert_eq!(ws["network"].as_str(), Some("ws"));
        assert_eq!(ws["ws-opts"]["path"].as_str(), Some("/ws"));
        assert_eq!(ws["ws-opts"]["headers"]["Host"].as_str(), Some("cdn.h.com"));

        let grpc = parse_uri("vless://u@h.com:443?type=grpc&serviceName=mygrpc&security=tls#grpc").unwrap();
        assert_eq!(grpc["network"].as_str(), Some("grpc"));
        assert_eq!(grpc["grpc-opts"]["grpc-service-name"].as_str(), Some("mygrpc"));

        let hu = parse_uri("vless://u@h.com:443?type=httpupgrade&path=%2Fup&host=up.h.com#hu").unwrap();
        assert_eq!(hu["network"].as_str(), Some("httpupgrade"));
        assert_eq!(hu["ws-opts"]["v2ray-http-upgrade"].as_bool(), Some(true));
        assert_eq!(hu["ws-opts"]["path"].as_str(), Some("/up"));
    }

    #[test]
    fn hysteria2_trojan_ss_vmess_tuic() {
        let hy2 = parse_uri("hy2://secret@hy.example.com:8443?sni=hy.example.com&insecure=1&obfs=salamander&obfs-password=opw#🇭🇰 HY2").unwrap();
        assert_eq!(hy2["type"].as_str(), Some("hysteria2"));
        assert_eq!(hy2["password"].as_str(), Some("secret"));
        assert_eq!(hy2["obfs"].as_str(), Some("salamander"));
        assert_eq!(hy2["obfs-password"].as_str(), Some("opw"));
        assert_eq!(hy2["skip-cert-verify"].as_bool(), Some(true));
        assert_eq!(hy2["name"].as_str(), Some("🇭🇰 HY2"));

        let tr = parse_uri("trojan://mypw@tr.example.com:443?sni=tr.example.com&fp=chrome#🇯🇵 Trojan").unwrap();
        assert_eq!(tr["type"].as_str(), Some("trojan"));
        assert_eq!(tr["password"].as_str(), Some("mypw"));

        // SIP002: base64("aes-128-gcm:pass123") = "YWVzLTEyOC1nY206cGFzczEyMw=="
        let ss = parse_uri("ss://YWVzLTEyOC1nY206cGFzczEyMw==@1.2.3.4:8388#SS 节点").unwrap();
        assert_eq!(ss["type"].as_str(), Some("ss"));
        assert_eq!(ss["cipher"].as_str(), Some("aes-128-gcm"));
        assert_eq!(ss["password"].as_str(), Some("pass123"));

        // VMess JSON base64: {"ps":"VM1","add":"v.com","port":"443","id":"1111","aid":"0","net":"ws","host":"v.com","path":"/v","tls":"tls"}
        let vmess_b64 = "eyJwcyI6IlZNMSIsImFkZCI6InYuY29tIiwicG9ydCI6IjQ0MyIsImlkIjoiMTExMSIsImFpZCI6IjAiLCJuZXQiOiJ3cyIsImhvc3QiOiJ2LmNvbSIsInBhdGgiOiIvdiIsInRscyI6InRscyJ9";
        let vm = parse_uri(&format!("vmess://{vmess_b64}")).unwrap();
        assert_eq!(vm["type"].as_str(), Some("vmess"));
        assert_eq!(vm["name"].as_str(), Some("VM1"));
        assert_eq!(vm["port"].as_u64(), Some(443));
        assert_eq!(vm["ws-opts"]["path"].as_str(), Some("/v"));

        let tu = parse_uri("tuic://uuid-1:pw-1@tuic.example.com:443?congestion_control=bbr&alpn=h3&sni=tuic.example.com#TUIC").unwrap();
        assert_eq!(tu["type"].as_str(), Some("tuic"));
        assert_eq!(tu["congestion-controller"].as_str(), Some("bbr"));
    }

    #[test]
    fn base64_subscription_decode() {
        // base64 of two URIs separated by \n
        let raw = "vless://5dfb7457-31a1-4be8-a417-b546d5bcfd69@137.220.37.153:443?security=reality&pbk=abc&sni=www.apple.com&sid=e3#🇺🇸 Node1\nhy2://pw@1.2.3.4:443?sni=a.com#🇯🇵 Node2";
        // Encode manually in test
        let b64 = encode_b64(raw.as_bytes());
        let decoded = decode_base64_utf8(&b64).unwrap();
        let list = parse_uris(&decoded);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["name"].as_str(), Some("🇺🇸 Node1"));
        assert_eq!(list[1]["name"].as_str(), Some("🇯🇵 Node2"));
    }

    fn encode_b64(data: &[u8]) -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
            let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(T[((n >> 18) & 63) as usize] as char);
            out.push(T[((n >> 12) & 63) as usize] as char);
            out.push(if chunk.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
            out.push(if chunk.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
        }
        out
    }
}
