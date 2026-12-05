# CLI 性能评估

脚本参数、Profile 与场景定义以 `scripts/benchmark_cli.py`、`scripts/benchmark_fixtures.py` 及专项脚本 `scripts/benchmark_*.py` 为准。历史报告在 Git 历史中，新结论写入 `dist/benchmarks/`（已 gitignore），需留档时贴入 PR 描述。

## 测量与比较规则

- 正式结论必须在同机、相近时间交错运行基线与候选（`scripts/eval_rust_release.py` / `scripts/eval_rust_workflows.py`），避免并行构建或跑测试干扰。有限样本只报告描述统计，不声称统计显著性。
- 修改 evaluator 或 fixture 后两边都须重跑，不绕过 `--baseline` 的 schema / fixture / 数据与脚本 hash 校验；比较子集时两边使用相同 `--case`。
- 计时包含 CLI 启动、读取、计算与输出写入，不计 `uv`/`uvx`/`npm` 启动器、下载安装或终端绘制；不清空 OS 页缓存，故不标注为冷磁盘性能。
- `executable_bytes` 对 Python 源码入口是解释器大小，不能直接与 Rust 原生二进制比较。
- Windows 暂不伪造峰值 RSS；macOS/Linux 从子进程 `RUSAGE_CHILDREN` 读取最大常驻内存。

## 覆盖缺口

- 核心 17 场景仅覆盖 Codex 与 OpenCode V2，扩展 6 场景补充 WAL、增量更新与本地 HTTP Collect，不代表全部 Provider 或损坏文件分布。
- 合成大文本具重复性，FTS 压缩与分词表现不等同于真实会话。
- 子进程隔离依赖 `benchmark_fixtures.py` 的环境变量白名单，不是 OS 沙箱；新增 Provider 发现入口时须同步更新隔离清单。
