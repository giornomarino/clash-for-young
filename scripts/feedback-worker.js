/**
 * Cloudflare Worker: Clash for Young 用户留言中转 → 自动创建私有 GitHub Issue
 *
 * 环境变量（在 Cloudflare Dashboard → Workers → Settings → Variables & Secrets 中配置）：
 * - GITHUB_TOKEN : Fine-grained PAT（仅授予目标私有仓库 Issues: Read and write 权限）
 * - GITHUB_REPO  : 目标私有仓库，例如 "giornomarino/cfy-feedback"
 */

const CATEGORY_MAP = {
  feedback: "用户留言",
  bug: "无法连接 / 报错",
  sub: "订阅导入 / 节点问题",
  route: "网站分流问题",
  feature: "功能建议",
  other: "其他问题",
};

const MAX_MSG = 2000;
const MAX_CONTACT = 120;

export default {
  async fetch(request, env) {
    if (request.method === "OPTIONS") {
      return new Response(null, { status: 204 });
    }
    if (request.method !== "POST") {
      return json({ ok: false, error: "Method not allowed" }, 405);
    }
    if (!env.GITHUB_TOKEN || !env.GITHUB_REPO) {
      return json({ ok: false, error: "Worker not configured" }, 500);
    }

    let body;
    try {
      body = await request.json();
    } catch {
      return json({ ok: false, error: "Invalid JSON" }, 400);
    }

    const message = String(body?.message || "").trim();
    if (!message || message.length > MAX_MSG) {
      return json({ ok: false, error: "Invalid message length" }, 400);
    }

    const category = Object.hasOwn(CATEGORY_MAP, body?.category) ? body.category : "other";
    const contact = String(body?.contact || "").trim().slice(0, MAX_CONTACT);
    if (!contact) {
      return json({ ok: false, error: "Contact is required" }, 400);
    }
    const meta = body?.meta && typeof body.meta === "object" ? body.meta : null;

    const edition = meta?.edition ? String(meta.edition).slice(0, 20) : "unknown";
    const summary = message.replace(/\s+/g, " ").slice(0, 48);
    const title = `[${CATEGORY_MAP[category]}] ${summary}${message.length > 48 ? "…" : ""}`;

    const lines = [
      "### 用户留言",
      "",
      message,
      "",
    ];

    if (contact) {
      lines.push("### 联系方式（仅私有仓库可见）", "", contact, "");
    }

    if (meta) {
      lines.push(
        "### 环境信息（已脱敏）",
        "",
        `- **应用**：${meta.appName || "-"} (\`${edition}\`) v${meta.version || "-"}`,
        `- **系统**：${meta.os || "-"} / ${meta.arch || "-"}（语言：${meta.language || "-"}）`,
        `- **状态**：connected=${Boolean(meta.connected)} · tun=${Boolean(meta.tunEnabled)} · global=${Boolean(meta.globalMode)}`,
        `- **订阅 / 节点**：${Number(meta.subCount || 0)} 个订阅 / ${Number(meta.nodeCount || 0)} 个节点`,
      );
      if (meta.errorContext) {
        lines.push("", "**异常摘要**：", "```", String(meta.errorContext).slice(0, 400), "```");
      }
      lines.push("");
    }

    const ghResp = await fetch(`https://api.github.com/repos/${env.GITHUB_REPO}/issues`, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${env.GITHUB_TOKEN}`,
        Accept: "application/vnd.github+json",
        "User-Agent": "clash-for-young-feedback-worker",
        "X-GitHub-Api-Version": "2022-11-28",
        "Content-Type": "application/json",
      },
      body: JSON.stringify({
        title,
        body: lines.join("\n"),
        labels: [category, edition].filter(Boolean),
      }),
    });

    if (!ghResp.ok) {
      const errText = await ghResp.text().catch(() => "");
      return json({ ok: false, error: `GitHub API ${ghResp.status}: ${errText.slice(0, 120)}` }, 502);
    }

    const created = await ghResp.json();
    return json({ ok: true, id: created.number }, 200);
  },
};

function json(data, status = 200) {
  return new Response(JSON.stringify(data), {
    status,
    headers: { "Content-Type": "application/json; charset=utf-8" },
  });
}
