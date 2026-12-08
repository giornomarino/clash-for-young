## 协议兼容、配置加固、实时诊断与链式代理 · Protocol compatibility, config hardening, live diagnostics & dialer-proxy

**中文**
- 新增通用节点链接与 Base64 订阅解析器：支持直接粘贴或批量导入 `vless://`（含 Reality）、`hysteria2://` / `hy2://`、`trojan://`、`ss://`、`vmess://`、`tuic://` 单节点链接，以及 3x-ui 等面板导出的 Base64 订阅，兼容含 Emoji 和空格的节点备注。
- 加固配置生成与校验流程：无损透传全部代理字段与嵌套配置，对 `short-id`、`uuid`、`password`、`public-key` 等敏感字段强制加引号保护，Reality 节点自动补全 `client-fingerprint: chrome` 与 `support-x25519mlkem768: true`（原生兼容 Xray v26.9.8+ / v26.11+），并在覆盖前执行 `mihomo -t` 预检。
- 升级测速错误分类与内置诊断能力：区分请求超时、API 404/鉴权失败与内核测速报错；节点列表新增一键「诊断」抓取握手 debug 日志；端口与日志页新增「在系统编辑器中打开」、日志级别临时切换与按节点名/IP 过滤的实时 Debug 日志抓取。
- 新增链式代理（`dialer-proxy`）配置：可为自建落地节点绑定前置节点或策略组，订阅更新后持久保留。

**English**
- Added universal URI & Base64 subscription parser: paste or batch-import `vless://` (including Reality), `hysteria2://` / `hy2://`, `trojan://`, `ss://`, `vmess://`, `tuic://` links and 3x-ui Base64 subscriptions with tolerant Emoji/space fragment decoding.
- Hardened config generation and validation: lossless proxy field passthrough, forced string quoting for sensitive fields (`short-id`, `uuid`, `password`, `public-key`, etc.), automatic `client-fingerprint: chrome` fallback for Reality nodes, and `mihomo -t` pre-flight check before overwriting `core/config.yaml`.
- Upgraded latency diagnostics: distinguishes timeouts, HTTP 404/auth failures, and core delay errors; added one-click per-node handshake debug log capture, "Open config in editor", live `log-level` switching, and filtered live debug log capture.
- Added persistent chained proxy (`dialer-proxy`) binding per node in the node list.
