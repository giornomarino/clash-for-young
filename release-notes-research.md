## 节点故障切换升级与 NetMedic 签名校验 · Smart failover & signed NetMedic install

**中文**
- 升级节点健康探测与自动故障切换策略：当前出口不可用时优先切换至同国家/地区的常规节点，再按美国、日本、台湾、新加坡、其他地区依次兜底，自动避开实验性/测试节点。
- 一键安装 NetMedic 新增严格的下载地址限制与 **Ed25519 发布签名校验**，大幅提升下载安装安全性。
- 强化内核崩溃重启预算控制、系统代理恢复与配置生成稳定性，并新增跨平台自动化测试流程。

**English**
- Upgraded node health checks and automatic failover: prefers healthy standard nodes in the same country/region, then falls back in US → JP → TW → SG → Other order while avoiding experimental/beta nodes.
- Added strict URL validation and **Ed25519 release signature verification** for one-click NetMedic installation.
- Improved core restart budgeting, system proxy handling, config generation reliability, and added automated cross-platform tests.
