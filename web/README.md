# 落地页运维说明

落地页托管于 Cloudflare Workers Static Assets。`just check-web` 只做本地构建与 E2E，`just deploy-web` 才会发布；合并 PR 不会自动部署网站。

## 资源生成

- **OG 图**：安装 web 依赖与 Playwright Chromium 后运行 `node web/scripts/generate-og.mjs`，生成 `web/public/assets/og-image.png` 与 `assets/github-og.png`（后者需在 GitHub Settings → Social preview 手动上传）。
- **字体子集**：页面/样式引入新字符或修改 `web/scripts/subset-fonts.py` 时，在 `web/` 下执行 `pnpm build && uv run scripts/subset-fonts.py && pnpm build` 并提交 `web/src/fonts/`（IBM Plex 保留名在子集内改名为 `Agent Dump Mono`）。

## 指南与缓存约定

- 新指南同步英文与中文（共用 frontmatter `slug`），保留既有 URL，并同步 `web/public/llms.txt`。
- 保留 `/_astro/*` 的 immutable 缓存；HTML 使用 Workers Static Assets 默认策略，避免叠加 Cache Everything 导致旧页缓存。不要手写带 hash 的预加载路径或预加载首屏以下图片。

## 部署与统计

- 部署仅使用全局 `cf`（不在项目依赖或 `mise.toml` 中安装）。升级全局 `cf` 后先执行 dry run：`just build-web && (cd web && node scripts/prepare-worker.mjs && cf deploy --prebuilt --dry-run)`，确认无误再 `just deploy-web`。
- 仅使用 Umami 采集正式域名 `agent-dump.xingkaixin.me`（历史数据先按 Hostname 过滤），不发送命令正文或会话内容；复制命令仅代表意向，skill 命令不算 CLI 安装转化。
- 必须在 Cloudflare 控制台保留正式域名的 `disable_rum: true` Configuration Rule（不由静态部署创建）；部署后检查页面不含 `static.cloudflareinsights.com/beacon.min.js`，并抽查三语首页、指南、404、`/sitemap.xml` 重定向及 `Link` 预加载头。
