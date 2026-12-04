//! 根据健康探测结果选节点，失效时优先保留出口国家。
use crate::app::AppState;
use crate::check::{self, Api};
use crate::configgen::{self, PickGroup, GROUP_DEFAULT, GROUP_FASTEST, LEVEL_PENALTY_MS};
use crate::core;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 多久探测一次正在用的节点
const PROBE_SECS: u64 = 30;
/// 多久测一次全组
const FULL_SECS: u64 = 300;
/// 正在用的节点连续几次探测不通就马上重测全组
const FAILS_TO_RETEST: u8 = 2;
/// 降级到实验节点后，连续几轮确认常规节点恢复就切回
const EXPERIMENT_RECOVERY_ROUNDS: u8 = 2;
/// 延迟取最近几次的平均
const SAMPLES: usize = 3;
/// 单次测速的超时（毫秒）
const TEST_TIMEOUT_MS: u64 = 5000;

#[derive(Default)]
struct GroupState {
    last_full: Option<Instant>,
    fails: u8,
    failed_over: bool,
    experiment_recovery_rounds: u8,
    /// 节点 → 最近几次测速（None = 不通）
    samples: HashMap<String, VecDeque<Option<u64>>>,
    /// 软件上次选的节点。内核重新加载配置后会回到第一个节点，靠它恢复
    chosen: Option<String>,
}

#[derive(Default)]
struct Inner {
    plan: Vec<PickGroup>,
    nodes: Vec<(String, NodeClass)>,
    revision: u64,
    state: HashMap<String, GroupState>,
    /// 最近一次全量测速中可用的节点集合（用于判断订阅是否失效过半）
    last_scan: Option<HashSet<String>>,
}

#[derive(Default)]
pub struct Picker {
    inner: Mutex<Inner>,
    wake: tokio::sync::Notify,
}

impl Picker {
    /// 配置重新生成后：换上新的分组清单，已经不归软件选的分组丢掉记录
    pub fn set_plan(&self, plan: Vec<PickGroup>, nodes: Vec<(String, NodeClass)>) {
        let mut inner = self.inner.lock().unwrap();
        let old = std::mem::replace(&mut inner.plan, plan);
        let Inner { plan, state, .. } = &mut *inner;
        state.retain(|name, _| {
            plan.iter().find(|p| p.name == *name) == old.iter().find(|p| p.name == *name)
                && plan.iter().any(|p| p.name == *name)
        });
        inner.nodes = nodes;
        inner.revision = inner.revision.wrapping_add(1);
    }

    /// 内核重新加载了配置（或默认地区换了）：马上检查一遍，不等下一个 30 秒
    pub fn kick(&self) {
        self.wake.notify_one();
    }

    /// 内核刚启动：下一轮全部重测
    pub fn restart(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.last_scan = None;
        for s in inner.state.values_mut() {
            s.last_full = None;
            s.fails = 0;
        }
        drop(inner);
        self.wake.notify_one();
    }

    pub fn record_scan(&self, alive: HashSet<String>) {
        self.inner.lock().unwrap().last_scan = Some(alive);
    }

    pub fn last_scan(&self) -> Option<HashSet<String>> {
        self.inner.lock().unwrap().last_scan.clone()
    }

    pub fn clear_scan(&self) {
        self.inner.lock().unwrap().last_scan = None;
    }

    /// 关闭自动故障转移时清除已切换状态
    pub fn reset_failover(&self) {
        let mut inner = self.inner.lock().unwrap();
        for s in inner.state.values_mut() {
            s.chosen = None;
            s.failed_over = false;
            s.experiment_recovery_rounds = 0;
        }
    }
}

fn record(samples: &mut HashMap<String, VecDeque<Option<u64>>>, node: &str, v: Option<u64>) {
    let q = samples.entry(node.to_string()).or_default();
    q.push_back(v);
    while q.len() > SAMPLES {
        q.pop_front();
    }
}

/// 平滑后的延迟：最近一次不通就算不通；否则取最近几次成功结果的平均
fn smoothed(q: &VecDeque<Option<u64>>) -> Option<u64> {
    q.back().copied().flatten()?;
    let ok: Vec<u64> = q.iter().filter_map(|x| *x).collect();
    Some(ok.iter().sum::<u64>() / ok.len() as u64)
}

#[derive(Clone, Default)]
pub struct NodeClass {
    country: Option<String>,
    experimental: bool,
}

const COUNTRY_HINTS: &[(&str, &[&str])] = &[
    (
        "us",
        &[
            "🇺🇸",
            "美国",
            "美國",
            "美西",
            "美东",
            "US",
            "USA",
            "United States",
            "洛杉矶",
            "洛杉磯",
            "纽约",
            "紐約",
            "西雅图",
            "圣何塞",
            "Los Angeles",
            "New York",
            "Seattle",
        ],
    ),
    (
        "jp",
        &[
            "🇯🇵", "日本", "JP", "Japan", "东京", "東京", "大阪", "Tokyo", "Osaka",
        ],
    ),
    (
        "tw",
        &["🇹🇼", "台湾", "台灣", "TW", "Taiwan", "台北", "Taipei"],
    ),
    ("sg", &["🇸🇬", "新加坡", "狮城", "獅城", "SG", "Singapore"]),
    ("hk", &["🇭🇰", "香港", "HK", "Hong Kong"]),
    (
        "kr",
        &["🇰🇷", "韩国", "韓國", "KR", "Korea", "首尔", "首爾", "Seoul"],
    ),
    (
        "gb",
        &[
            "🇬🇧",
            "英国",
            "英國",
            "UK",
            "GB",
            "London",
            "伦敦",
            "倫敦",
            "United Kingdom",
        ],
    ),
    (
        "de",
        &[
            "🇩🇪",
            "德国",
            "德國",
            "DE",
            "Germany",
            "Frankfurt",
            "法兰克福",
            "法蘭克福",
        ],
    ),
    (
        "fr",
        &["🇫🇷", "法国", "法國", "FR", "France", "Paris", "巴黎"],
    ),
    (
        "ca",
        &["🇨🇦", "加拿大", "CA", "Canada", "Toronto", "Vancouver"],
    ),
    (
        "au",
        &[
            "🇦🇺",
            "澳大利亚",
            "澳洲",
            "AU",
            "Australia",
            "Sydney",
            "悉尼",
        ],
    ),
    (
        "nl",
        &["🇳🇱", "荷兰", "荷蘭", "NL", "Netherlands", "Amsterdam"],
    ),
    (
        "my",
        &["🇲🇾", "马来西亚", "馬來西亞", "MY", "Malaysia", "吉隆坡"],
    ),
    ("vn", &["🇻🇳", "越南", "VN", "Vietnam"]),
    ("in", &["🇮🇳", "印度", "India", "Mumbai", "孟买"]),
    ("ru", &["🇷🇺", "俄罗斯", "俄羅斯", "RU", "Russia"]),
];

fn country_hint(text: &str) -> Option<String> {
    use crate::subscription::keyword_hits;
    let mut chars = text.chars().peekable();
    let flag_start = '🇦' as u32;
    while let Some(first) = chars.next() {
        if ('🇦'..='🇿').contains(&first) {
            if let Some(second @ '🇦'..='🇿') = chars.peek().copied() {
                return Some(
                    [first, second]
                        .into_iter()
                        .filter_map(|ch| char::from_u32('a' as u32 + ch as u32 - flag_start))
                        .collect(),
                );
            }
        }
    }
    let mut matches = COUNTRY_HINTS
        .iter()
        .filter(|(_, hints)| hints.iter().any(|hint| keyword_hits(hint, text)));
    let first = matches.next()?;
    matches.next().is_none().then(|| first.0.to_string())
}

fn country_field_code(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.len() == 2 && trimmed.bytes().all(|b| b.is_ascii_alphabetic()) {
        let lower = trimmed.to_ascii_lowercase();
        return Some(if lower == "uk" { "gb".to_string() } else { lower });
    }
    country_hint(trimmed)
}

fn experimental(text: &str) -> bool {
    static MARKER: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    MARKER.get_or_init(|| regex::Regex::new(
        r"(?i)实验|實驗|试验|試驗|(?:^|[^a-z])(?:experimental|experiment|beta|alpha|test)(?:$|[^a-z])"
    ).unwrap()).is_match(text)
}

pub fn classify(parsed: &crate::subscription::Parsed) -> Vec<(String, NodeClass)> {
    parsed
        .proxies
        .iter()
        .filter_map(|proxy| {
            let name = proxy.get("name")?.as_str()?;
            let country = proxy
                .get("country")
                .and_then(|v| v.as_str())
                .and_then(country_field_code)
                .or_else(|| country_hint(name))
                .or_else(|| {
                    parsed
                        .regions
                        .iter()
                        .filter(|r| !r.id.is_empty() && r.nodes.iter().any(|n| n == name))
                        .find_map(|r| {
                            country_hint(&r.flag)
                                .or_else(|| country_hint(&r.name))
                                .or_else(|| country_hint(&r.id))
                        })
                });
            let experimental = proxy
                .get("experimental")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
                || experimental(name);
            Some((
                name.to_string(),
                NodeClass {
                    country,
                    experimental,
                },
            ))
        })
        .collect()
}

pub fn is_experimental(nodes: &[(String, NodeClass)], name: &str) -> bool {
    nodes
        .iter()
        .any(|(n, class)| n == name && class.experimental)
}

fn replacement_tier(candidate: &NodeClass, current: Option<&NodeClass>) -> u8 {
    if candidate.experimental {
        return 6;
    }
    let country = candidate.country.as_deref();
    if country.is_some() && country == current.and_then(|n| n.country.as_deref()) {
        return 0;
    }
    match country {
        Some("us") => 1,
        Some("jp") => 2,
        Some("tw") => 3,
        Some("sg") => 4,
        _ => 5,
    }
}

/// 健康时沿用组内测速和 Pro 的级别权重，降级后不主动切回较高优先级的出口。
fn choose(
    g: &PickGroup,
    nodes: &[(String, NodeClass)],
    delays: &HashMap<String, u64>,
    current: &str,
) -> Option<String> {
    let score = |name: &str| {
        delays
            .get(name)
            .map(|delay| delay + u64::from(g.level(name)) * LEVEL_PENALTY_MS)
    };
    let current_class = nodes
        .iter()
        .find(|(name, _)| name == current)
        .map(|(_, class)| class);
    let pick = if let Some(current_score) = score(current).filter(|_| current_class.is_some()) {
        if !g.nodes.iter().any(|name| name == current) {
            return None;
        }
        nodes
            .iter()
            .filter(|(name, class)| !class.experimental && g.nodes.contains(name))
            .filter_map(|(name, _)| score(name).map(|s| (name, s)))
            .min_by_key(|(_, score)| *score)
            .filter(|(_, best)| {
                (current_class.is_some_and(|class| class.experimental) && g.nodes.len() > 1)
                    || best.saturating_add(g.tolerance) <= current_score
            })
            .map(|(name, _)| name)
    } else {
        nodes
            .iter()
            .filter_map(|(name, class)| {
                score(name).map(|s| (name, replacement_tier(class, current_class), s))
            })
            .min_by_key(|(_, tier, score)| (*tier, *score))
            .map(|(name, _, _)| name)
    };
    pick.filter(|name| name.as_str() != current).cloned()
}

/// 降级到实验节点后，若常规节点连续两轮恢复健康，按地理优先级切回常规节点。
fn choose_after_scan(
    g: &PickGroup,
    nodes: &[(String, NodeClass)],
    alive: &HashMap<String, u64>,
    current: &str,
    failed_over: bool,
    recovery_rounds: &mut u8,
) -> Option<String> {
    let current_is_healthy = alive.contains_key(current);
    if !current_is_healthy {
        *recovery_rounds = 0;
        return choose(g, nodes, alive, current);
    }
    if is_experimental(nodes, current) {
        let current_class = nodes
            .iter()
            .find(|(name, _)| name == current)
            .map(|(_, class)| class);
        let best_regular = nodes
            .iter()
            .filter(|(name, class)| !class.experimental && name.as_str() != current)
            .filter_map(|(name, class)| {
                alive.get(name).map(|delay| {
                    let score = delay + u64::from(g.level(name)) * LEVEL_PENALTY_MS;
                    (name, replacement_tier(class, current_class), score)
                })
            })
            .min_by_key(|(_, tier, score)| (*tier, *score))
            .map(|(name, _, _)| name.clone());
        if let Some(best) = best_regular {
            *recovery_rounds = recovery_rounds.saturating_add(1);
            if *recovery_rounds >= EXPERIMENT_RECOVERY_ROUNDS {
                *recovery_rounds = 0;
                return Some(best);
            }
        } else {
            *recovery_rounds = 0;
        }
        return None;
    }
    *recovery_rounds = 0;
    if failed_over {
        None
    } else {
        choose(g, nodes, alive, current)
    }
}

async fn node_delay(api: &Api, node: &str) -> Option<u64> {
    let path = format!(
        "/proxies/{}/delay?timeout={TEST_TIMEOUT_MS}&url={}",
        urlencoding::encode(node),
        urlencoding::encode(&configgen::test_url())
    );
    check::api_get(api, &path)
        .await
        .ok()
        .and_then(|v| v["delay"].as_u64())
}

/// 测全组：返回能连上的节点的延迟。Err = 控制 API 连不上（这一轮作废，不能当成节点全挂了）
async fn group_delays(api: &Api, group: &str) -> Result<HashMap<String, u64>, String> {
    let path = format!(
        "/group/{}/delay?timeout={TEST_TIMEOUT_MS}&url={}",
        urlencoding::encode(group),
        urlencoding::encode(&configgen::test_url())
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = client.get(format!("http://{}{}", api.controller, path));
    if !api.secret.is_empty() {
        req = req.bearer_auth(&api.secret);
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED
        || resp.status() == reqwest::StatusCode::NOT_FOUND
    {
        return Err(format!("group delay: {}", resp.status()));
    }
    // 全部超时的时候内核返回的是错误信息（没有节点延迟），这里就是空表
    let v: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    Ok(v.as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, d)| d.as_u64().filter(|d| *d > 0).map(|d| (k.clone(), d)))
                .collect()
        })
        .unwrap_or_default())
}

/// 检查一遍所有由软件选节点的分组
pub async fn tick(app: &AppState) {
    if !app.core.is_running() {
        return;
    }
    let (plan, nodes, revision) = {
        let inner = app.picker.inner.lock().unwrap();
        (inner.plan.clone(), inner.nodes.clone(), inner.revision)
    };
    if plan.is_empty() {
        return;
    }
    let api = app.api();
    let Ok(all) = check::api_get(&api, "/proxies").await else {
        return;
    };
    let pmap = &all["proxies"];
    let default_now = check::str_of(&pmap[GROUP_DEFAULT], "now");
    let failover_enabled = app.settings.lock().unwrap().failover_enabled;
    let mut full_scan = None;
    for g in &plan {
        // 内核还没换上新配置
        if check::str_of(&pmap[&g.name], "type") != "Selector" {
            continue;
        }
        // 没在用的分组不测，省流量；等用上了再测
        if !(g.used || default_now == g.name) {
            continue;
        }
        let (chosen, mut full) = {
            let mut inner = app.picker.inner.lock().unwrap();
            let s = inner.state.entry(g.name.clone()).or_default();
            (
                s.chosen.clone(),
                s.last_full
                    .map_or(true, |t| t.elapsed() >= Duration::from_secs(FULL_SECS)),
            )
        };
        let mut cur = check::str_of(&pmap[&g.name], "now");
        // 配置重新加载后内核回到了第一个节点：恢复成上次选的（仅开启自动故障转移时）
        if failover_enabled {
            if let Some(c) = chosen {
                if c != cur && nodes.iter().any(|(name, _)| name == &c) {
                    let Ok(_op) = app.op.try_lock() else { continue };
                    if app.picker.inner.lock().unwrap().revision != revision {
                        return;
                    }
                    if core::select(&api, &g.name, &c).await.is_ok() {
                        cur = c;
                    }
                }
            }
        }
        if !full {
            let d = node_delay(&api, &cur).await;
            let mut inner = app.picker.inner.lock().unwrap();
            if inner.revision != revision {
                return;
            }
            let s = inner.state.entry(g.name.clone()).or_default();
            record(&mut s.samples, &cur, d);
            if d.is_some() {
                s.fails = 0;
            } else {
                s.fails += 1;
                full = s.fails >= FAILS_TO_RETEST;
            }
        }
        if !full {
            continue;
        }
        // All managed selectors contain the same candidates. One scan is enough for this tick.
        if full_scan.is_none() {
            let scan = group_delays(&api, GROUP_FASTEST).await;
            if let Ok(ref delays) = scan {
                app.picker.record_scan(delays.keys().cloned().collect());
            }
            full_scan = Some(scan);
        }
        let Some(Ok(delays)) = full_scan.as_ref() else {
            continue;
        };
        let pick = {
            let mut inner = app.picker.inner.lock().unwrap();
            if inner.revision != revision {
                return;
            }
            let s = inner.state.entry(g.name.clone()).or_default();
            s.samples
                .retain(|n, _| nodes.iter().any(|(name, _)| name == n));
            for (n, _) in &nodes {
                record(&mut s.samples, n, delays.get(n).copied());
            }
            s.last_full = Some(Instant::now());
            s.fails = 0;
            if !failover_enabled {
                continue;
            }
            let alive: HashMap<String, u64> = s
                .samples
                .iter()
                .filter_map(|(n, q)| smoothed(q).map(|d| (n.clone(), d)))
                .collect();
            let current_is_healthy = alive.contains_key(&cur);
            let failed_over = s.failed_over;
            let pick = choose_after_scan(
                g,
                &nodes,
                &alive,
                &cur,
                failed_over,
                &mut s.experiment_recovery_rounds,
            );
            (pick, !current_is_healthy)
        };
        let (pick, current_failed) = pick;
        let Ok(_op) = app.op.try_lock() else { continue };
        if app.picker.inner.lock().unwrap().revision != revision {
            return;
        }
        if let Some(best) = &pick {
            if core::select(&api, &g.name, best).await.is_err() {
                continue;
            }
        }
        let switched_after_failure = pick.is_some() && current_failed;
        let now_using = pick.unwrap_or(cur);
        if nodes.iter().any(|(name, _)| name == &now_using) {
            let mut inner = app.picker.inner.lock().unwrap();
            let state = inner.state.entry(g.name.clone()).or_default();
            state.chosen = Some(now_using);
            state.failed_over |= switched_after_failure;
        }
    }
}

/// 后台循环：每 30 秒一轮，被叫醒（配置重新加载、内核启动）时马上来一轮
pub async fn run(app: &AppState) {
    loop {
        let _ =
            tokio::time::timeout(Duration::from_secs(PROBE_SECS), app.picker.wake.notified()).await;
        tick(app).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(tolerance: u64) -> PickGroup {
        PickGroup {
            name: "美国".into(),
            nodes: vec!["a".into(), "b".into(), "保底".into()],
            levels: [("保底".to_string(), 1u8)].into_iter().collect(),
            tolerance,
            used: true,
        }
    }

    fn test_choose(g: &PickGroup, delays: &HashMap<String, u64>, current: &str) -> Option<String> {
        let nodes = g
            .nodes
            .iter()
            .map(|name| (name.clone(), NodeClass::default()))
            .collect::<Vec<_>>();
        choose(g, &nodes, delays, current)
    }

    fn d(list: &[(&str, u64)]) -> HashMap<String, u64> {
        list.iter().map(|(n, v)| (n.to_string(), *v)).collect()
    }

    #[test]
    fn dead_node_uses_country_then_regional_order_and_avoids_experiments() {
        let classes = [
            ("🇯🇵 original", Some("jp"), false),
            ("🇯🇵 normal", Some("jp"), false),
            ("🇯🇵 Beta", Some("jp"), true),
            ("🇺🇸 normal", Some("us"), false),
            ("🇹🇼 normal", Some("tw"), false),
            ("🇸🇬 normal", Some("sg"), false),
            ("🇩🇪 normal", Some("de"), false),
        ]
        .into_iter()
        .map(|(name, country, experimental)| {
            (
                name.into(),
                NodeClass {
                    country: country.map(String::from),
                    experimental,
                },
            )
        })
        .collect::<Vec<_>>();
        let g = PickGroup {
            nodes: vec!["🇯🇵 original".into()],
            ..Default::default()
        };
        let mut delays = d(&[
            ("🇯🇵 normal", 400),
            ("🇯🇵 Beta", 1),
            ("🇺🇸 normal", 10),
            ("🇹🇼 normal", 8),
            ("🇸🇬 normal", 7),
            ("🇩🇪 normal", 6),
        ]);
        for expected in [
            "🇯🇵 normal",
            "🇺🇸 normal",
            "🇹🇼 normal",
            "🇸🇬 normal",
            "🇩🇪 normal",
            "🇯🇵 Beta",
        ] {
            assert_eq!(
                choose(&g, &classes, &delays, "🇯🇵 original").as_deref(),
                Some(expected)
            );
            delays.remove(expected);
        }
        assert_eq!(choose(&g, &classes, &delays, "🇯🇵 original"), None);
    }

    #[test]
    fn country_and_experiment_can_be_detected_without_proxy_groups() {
        assert_eq!(country_hint("🇯🇵 Tokyo-01").as_deref(), Some("jp"));
        assert_eq!(country_hint("新加坡 01").as_deref(), Some("sg"));
        assert_eq!(country_field_code("BR").as_deref(), Some("br"));
        assert_eq!(country_field_code("UK").as_deref(), Some("gb"));
        assert!(experimental("🇸🇬 Beta-01"));
        assert!(!experimental("Fastest US"));
    }

    #[test]
    fn experimental_fallback_recovers_after_two_healthy_rounds() {
        let classes = [
            ("🇧🇷 Beta-01", Some("br"), true),
            ("🇧🇷 Reg-01", Some("br"), false),
            ("🇺🇸 Reg-01", Some("us"), false),
        ]
        .into_iter()
        .map(|(name, country, experimental)| {
            (
                name.into(),
                NodeClass {
                    country: country.map(String::from),
                    experimental,
                },
            )
        })
        .collect::<Vec<_>>();
        let g = PickGroup {
            nodes: vec!["🇧🇷 Beta-01".into()],
            ..Default::default()
        };
        let mut recovery = 0;
        let alive = d(&[("🇧🇷 Beta-01", 20), ("🇧🇷 Reg-01", 120), ("🇺🇸 Reg-01", 10)]);
        // First healthy round: wait for confirmation
        assert_eq!(
            choose_after_scan(&g, &classes, &alive, "🇧🇷 Beta-01", true, &mut recovery),
            None
        );
        assert_eq!(recovery, 1);
        // Second consecutive healthy round: switch back preferring same country (br) over us
        assert_eq!(
            choose_after_scan(&g, &classes, &alive, "🇧🇷 Beta-01", true, &mut recovery).as_deref(),
            Some("🇧🇷 Reg-01")
        );
        assert_eq!(recovery, 0);
        // Once on a healthy regular node after failover, do not flap further
        assert_eq!(
            choose_after_scan(&g, &classes, &alive, "🇧🇷 Reg-01", true, &mut recovery),
            None
        );
    }

    #[test]
    fn picker_level_adds_200ms() {
        let g = group(150);
        // 保底节点快 100ms：加上 200ms 后不如 0 级，用 0 级
        assert_eq!(
            test_choose(&g, &d(&[("a", 300), ("保底", 200)]), ""),
            Some("a".into())
        );
        // 保底节点快 250ms：加上 200ms 仍然更快，但只好 50ms，不到门槛，不换
        assert_eq!(test_choose(&g, &d(&[("a", 300), ("保底", 50)]), "a"), None);
        // 0 级很慢：保底节点加 200ms 后仍好 150ms 以上，换
        assert_eq!(
            test_choose(&g, &d(&[("a", 600), ("保底", 100)]), "a"),
            Some("保底".into())
        );
        // 0 级恢复后换回来
        assert_eq!(
            test_choose(&g, &d(&[("a", 100), ("保底", 100)]), "保底"),
            Some("a".into())
        );
    }

    #[test]
    fn picker_tolerance_150() {
        let g = group(150);
        assert_eq!(
            test_choose(&g, &d(&[("a", 249), ("b", 100)]), "a"),
            None,
            "相差 149ms 不换"
        );
        assert_eq!(
            test_choose(&g, &d(&[("a", 250), ("b", 100)]), "a"),
            Some("b".into()),
            "相差 150ms 换"
        );
        // 稳定线路：门槛 3000，只有不通才换
        let st = group(3000);
        assert_eq!(test_choose(&st, &d(&[("a", 2000), ("b", 50)]), "a"), None);
        assert_eq!(test_choose(&st, &d(&[("b", 50)]), "a"), Some("b".into()));
    }

    #[test]
    fn picker_dead_nodes() {
        let g = group(150);
        // 现在的节点不通：不管门槛，换到最好的
        assert_eq!(
            test_choose(&g, &d(&[("b", 900), ("保底", 800)]), "a"),
            Some("b".into())
        );
        // 0 级全不通：用保底
        assert_eq!(
            test_choose(&g, &d(&[("保底", 800)]), "a"),
            Some("保底".into())
        );
        // 全不通：不动
        assert_eq!(test_choose(&g, &d(&[]), "a"), None);
        // 现在的节点已经不在组里（订阅更新后没了）
        assert_eq!(
            test_choose(&g, &d(&[("a", 100), ("x", 1)]), "x"),
            Some("a".into())
        );
        // 分数一样：用排在前面的
        assert_eq!(
            test_choose(&g, &d(&[("a", 100), ("b", 100)]), ""),
            Some("a".into())
        );
    }

    #[test]
    fn picker_smoothing() {
        let mut m = HashMap::new();
        for v in [Some(100), Some(400), Some(100)] {
            record(&mut m, "a", v);
        }
        assert_eq!(smoothed(&m["a"]), Some(200));
        record(&mut m, "a", Some(100));
        assert_eq!(m["a"].len(), SAMPLES);
        assert_eq!(smoothed(&m["a"]), Some(200));
        // 最近一次不通：算不通
        record(&mut m, "a", None);
        assert_eq!(smoothed(&m["a"]), None);
        // 恢复后只算成功的那几次
        record(&mut m, "a", Some(300));
        assert_eq!(smoothed(&m["a"]), Some(200));
    }
}
