# 留言中转（Cloudflare Worker → 私有 GitHub Issue）部署指南

用户在客户端内提交留言时**不需要 GitHub 账号**，客户端会把内容 POST 到你的 Cloudflare Worker，由 Worker 自动在你的**私有 GitHub 仓库**里创建一条 Issue（用户填写的联系方式不会公开）。

## 1. 创建私有 GitHub 仓库 + Fine-grained Token

1. 在 GitHub 新建一个 **Private** 仓库（例如 `cfy-feedback`），专门用来收用户留言。
2. 打开 GitHub → **Settings → Developer settings → Personal access tokens → Fine-grained tokens → Generate new token**：
   - **Repository access**：只选 `Only select repositories` → 选中刚建的 `cfy-feedback`。
   - **Permissions → Repository permissions → Issues**：设为 **Read and write**。
   - 生成并复制这个 Token。

## 2. 部署 Cloudflare Worker（免费版每天 10 万次请求）

1. 登录 [Cloudflare Dashboard](https://dash.cloudflare.com/) → **Workers & Pages → Create → Create Worker**。
2. 起个名字（例如 `cfy-feedback`），点 **Deploy**，再点 **Edit code**，把同目录的 [feedback-worker.js](./feedback-worker.js) 完整粘贴进去并点 **Deploy**。
3. 回到 Worker 的 **Settings → Variables and Secrets**，添加两条配置：
   - `GITHUB_REPO`（Text）：填入 `你的用户名/cfy-feedback`
   - `GITHUB_TOKEN`（Secret）：填入第 1 步生成的 Token
4. 复制 Worker 的访问地址（例如 `https://cfy-feedback.<你的子域>.workers.dev`）。

## 3. 配置到客户端

- **本地调试测试**：启动前带上环境变量即可，无需改代码：
  ```bash
  CFY_FEEDBACK_URL="https://cfy-feedback.<你的子域>.workers.dev" npm run dev
  ```
- **正式打包（GitHub Actions / 本地构建）**：在构建环境（或 GitHub Repo Secrets）里设置环境变量 `CFY_FEEDBACK_URL`，Rust 编译时会自动通过 `option_env!("CFY_FEEDBACK_URL")` 打进安装包。
