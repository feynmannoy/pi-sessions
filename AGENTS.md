# pis 项目指南

## 构建与交付

- 日常开发、调试和回归：`cargo build --locked --bin pis`，运行 `./target/debug/pis`。
- 需要交付给用户日常使用：`cargo build --release --locked --bin pis`，产物为 `./target/release/pis`。若需全部 CLI（含 `pi-sessions`），省略 `--bin pis`；两者共用实现。
- 两种构建互不更新。交付时写清本次构建的路径；不要默认覆盖 `PATH` 中的版本。若运行 `pis` 看不到改动，先用 `command -v pis` 确认命中的程序，再用明确的产物路径验证。

## 常用验证

- Rust：`cargo fmt --check`、`cargo test --locked`。
- Pi 扩展：`node --test tests/*.test.mjs`（需要支持直接导入 `.ts` 的 Node，无需安装前端依赖）。
- 终端交互、切换窗口、启动或退出：先构建 debug，再跑 `python3 tests/pty_regression.py target/debug/pis`。单测可在末尾加 `Regression.test_…`。测试使用临时 tmux 服务和假的 `pi`，无需真实模型或凭据，不要用真实管理器代替测试。

## 常改位置

| 改动 | 入口 |
| --- | --- |
| CLI、列表状态、选择与导航 | `src/lib.rs`（`src/main.rs` 和 `src/bin/pis.rs` 都调用它） |
| tmux 窗口启动、切换、追踪 | `src/tmux.rs` |
| Ctrl+s 浮层 | `src/popup.rs`（入口）、`src/ui/switcher.rs`（绘制） |
| 会话文件、索引与预览 | `src/session.rs`、`src/worker.rs` |
| Pi `/back`、`/add` 与自动命名 | `extensions/back.ts`、`extensions/auto-name.ts`；由 `src/ops.rs` 内嵌并在启动 Pi 时加载 |

## 容易踩坑

- `pis` 用独立的 tmux 服务；调试它用 `tmux -L pis`。不要为了验证改动杀掉用户的 tmux 服务或正在运行的 Pi。
- 替换二进制不会更新已经运行的管理器或 Pi 窗口；仅退出前台再进入可能仍会连回旧管理器。验证新版时优先走隔离测试。扩展改动需要由新版 `pis` 启动新的 Pi 窗口。
- `/add` 应在同一工作目录新开窗口，不中断旧会话；不要覆盖 Pi 原生 `/new`。切换列表的 `Running` / `History` 表示窗口是否已打开，转圈和对勾表示回复状态。
