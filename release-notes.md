## 修复增强模式（TUN）下 Google 搜索无法访问 · Fixed Google Search failing in Enhanced (TUN) mode

**中文**
- 修复：增强模式（TUN）下系统默认 DNS 为路由器局域网地址（如 `192.168.0.1`）时，DNS 查询绕过虚拟网卡导致拿到污染 IP、无法使用 Google 搜索的问题。
- 加固：TUN 模式启用严格路由（`strict-route: true`），防止局域网 DNS 绕过 `dns-hijack` 与 `fake-ip`。
- 加固：全局启用域名嗅探（`sniffer`，开启 `override-destination: true`、`force-dns-mapping: true` 与 `parse-pure-ip: true`），兜底纠正裸 IP / 污染 IP 连接并让按域名分流规则在 TUN 模式下稳定生效。

**English**
- Fixed: Google Search timing out in Enhanced (TUN) mode when the system DNS is a LAN router IP (e.g. `192.168.0.1`) that bypassed `utun` and returned poisoned IPs.
- Improved: enabled `tun.strict-route: true` so LAN DNS queries no longer bypass `dns-hijack` and `fake-ip`.
- Improved: enabled domain `sniffer` globally (`override-destination: true`, `force-dns-mapping: true`, `parse-pure-ip: true`) to recover from poisoned/raw-IP connections and keep domain-based site routing accurate in TUN mode.
