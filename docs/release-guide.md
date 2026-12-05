# 版本发布指南

本指南只记录发版授权边界、两套更新日志分工及无法从脚本推断的发布运维规则；构建与校验命令见 `justfile` 与 `.github/workflows/{build-artifacts,release,distribution}.yml`。

## 1. 两套更新日志的分工

1. **代码库开发日志（`CHANGELOG.md` & `docs/zh/CHANGELOG.md`）**：面向贡献者与打包者，记录技术修复、重构与边界变更；只在发版 PR 更新。
2. **落地页更新日志（`web/src/lib/i18n.ts` 的 `updates` 顶部条目，`en`/`zh`/`ja` 三语）**：面向产品用户与搜索爬虫，写明实际价值、典型命令与场景词。列表首项即最新版本，无需额外标志字段。

## 2. 发版准备流程（Agent 终点为创建 PR）

1. 以 `git log $(git describe --tags --abbrev=0)..HEAD --oneline` 整理变更。
2. 修改单一版本源 `Cargo.toml`，运行 `cargo check --workspace` 同步 `Cargo.lock`，再运行 `just build-npm` 同步 npm 包版本。
3. 同步更新 `CHANGELOG.md`、`docs/zh/CHANGELOG.md`、`web/src/lib/i18n.ts` 及受影响的用户 README。
4. 运行本地检查：`just isok`。注意：当本机缺少 `node` 或 `pnpm` 时，`just isok` 会跳过 `test-npm` / `check-web` 并退出 `0`；发版准备必须确认这两项实际执行通过，最终以 PR CI 全量矩阵为准。
5. 创建分支 `release/vX.Y.Z`，提交英文描述的 PR，等待 CI 全绿后向用户汇报。

## 3. 用户自主发布边界（Agent 严禁代执行）

PR 合并（`gh pr merge <PR> --squash --delete-branch`）以及在 `main` 创建并推送 `vX.Y.Z` tag 完全由用户自行操作。

## 4. 构建与渠道同步要点

- `packaging/build-constraints.txt` 只能由 `just update-build-constraints` 重新生成，不得关闭 PEP 517 build isolation 或 `--require-hashes`。
- `.cargo/config.toml` 通过 `LIBSQLITE3_FLAGS` 关闭 SQLite 内存统计以避免并行读取锁争用；sdist 经 `pyproject.toml` 携带该文件。
- 最低兼容基线：Linux glibc ≥ 2.17（不发布 musl/Linux ARM64）、macOS x64 ≥ 10.12 / arm64 ≥ 11.0、Windows x64 MSVC。Python 性能对照参考固定为 `0.15.9`，不随发版升级。
- `distribution.yml` 使用仓库 Secret `DISTRIBUTION_TOKEN`（需对 `xingkaixin/homebrew-tap` 与 `xingkaixin/scoop-bucket` 有 Contents 读写权限）同步渠道清单。渠道同步失败不回滚已发布的 PyPI/npm/Release；修复后在 Actions 手动触发 `Sync installation channels` 并传入最新稳定 tag（拒绝旧 tag，且校验 `SHA256SUMS` 完全一致）。
