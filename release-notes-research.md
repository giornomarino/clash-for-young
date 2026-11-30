## 优化增强模式（TUN）加载速度 · Faster loading in Enhanced (TUN) mode

**中文**
- 修复：增强模式下访问 X (Twitter) 等网站时，图片和视频加载明显变慢的问题（将 QUIC / UDP 443 拦截规则提升至最高优先级，避免被站点规则绕过，无需手动修改浏览器设置）
- 优化：增强模式虚拟网卡显式使用标准 MTU 1500，减少大体积图片和视频流的分片重传
- 优化：补全 TCP DNS 劫持（`tcp://any:53`），同时保留其他 UDP 流量经代理转发以保护隐私

**English**
- Fixed: slow image and video loading on sites like X (Twitter) in Enhanced (TUN) mode (moved the QUIC / UDP 443 reject rule to the top so site/custom rules no longer bypass it—no browser flags needed)
- Improved: explicitly set TUN MTU to 1500 to avoid jumbo-frame fragmentation stalls on high-throughput media streams
- Improved: added TCP DNS hijacking (`tcp://any:53`) while keeping other UDP traffic proxied for privacy
