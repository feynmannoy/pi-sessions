# pis 项目指南

## 项目功能

`pis`（也可用 `pi-sessions`）是 Pi 的会话管理器。它不替代 Pi：Pi 负责运行代理和保存会话，`pis` 负责浏览记录、管理终端窗口，以及从局域网访问会话。日常终端使用需要 `pi` 和 `tmux`。

- **终端管理**：浏览、预览和分页加载历史会话；打开、新建、重命名会话，或关闭正在运行的窗口。关闭窗口与删除历史文件是不同操作。
- **Pi 窗口内操作**：`Ctrl+s` 搜索与切换会话，`Ctrl+e` 浏览当前工作区，`Ctrl+o` 查看本次运行收录的文件和链接。`/back` 返回管理页，`/add` 在同一目录另开窗口；新会话可在首轮成功后自动命名。
- **手机网页**：管理页按 `Ctrl+k` 启动局域网 HTTPS 服务并显示配对码。配对后可浏览会话、从电脑提供的目录新建、重命名、关闭窗口及把历史移到废纸篓。浏览历史不会启动 Pi，第一次发送才恢复原会话；网页和终端共用同一个 Pi 进程。

## 实现概览

1. **会话读取与预览**：`session.rs` 读取 Pi 的 JSONL 会话文件；`worker.rs` 在后台分批索引和生成预览。默认加载最近 72 小时的记录，较早历史由 `Load more` 按批请求；切换选中项时取消过时的预览请求。`ui.rs` 用 Ratatui/Crossterm 绘制界面并渲染 Markdown。
2. **窗口生命周期**：`lib.rs` 处理 CLI、输入和列表状态，`tmux.rs` 在独立的 tmux 服务中追踪管理页与 Pi 窗口。打开 `Running` 直接切换窗口；打开 `History` 才启动 Pi 恢复会话。`ops.rs` 在启动 Pi 时加载编译进二进制的扩展。
3. **Web 与 Pi 通信**：浏览器轮询 Rust 服务提供的列表和会话状态；Web 服务通过本机 Unix socket 与 `web-bridge.ts` 交换逐行 JSON。扩展监听 Pi 事件并报告回复和工具状态，收到消息后校验会话 ID 和空闲状态，再交给 Pi。历史预览从会话文件读取，不会启动 Pi；打开窗口与历史文件操作共用 tmux 文件锁。浏览器资源直接嵌入二进制，不需要独立前端构建。

## 构建与交付

- 日常开发、调试和回归：`cargo build --locked --bin pis`，运行 `./target/debug/pis`。
- 需要交付给用户日常使用：`cargo build --release --locked --bin pis`，产物为 `./target/release/pis`。若需全部 CLI（含 `pi-sessions`），省略 `--bin pis`；两者共用实现。
- 两种构建互不更新。交付时写清本次构建的路径；不要默认覆盖 `PATH` 中的版本。若运行 `pis` 看不到改动，先用 `command -v pis` 确认命中的程序，再用明确的产物路径验证。

## 常用验证

- Rust：`cargo fmt --check`、`cargo test --locked`。
- Pi 扩展：`node --test tests/*.test.mjs`（需要支持直接导入 `.ts` 的 Node，无需安装前端依赖）。
- 终端交互、切换窗口、启动或退出：先构建 debug，再跑 `python3 tests/pty_regression.py target/debug/pis`。单测可在末尾加 `Regression.test_…`。测试使用临时 tmux 服务和假的 `pi`，无需真实模型或凭据，不要用真实管理器代替测试。
- 手机网页配对与消息往返：构建 debug 后运行 `python3 tests/pty_regression.py target/debug/pis Regression.test_web_hotkey_pairs_to_a_window_opened_before_the_server`。该用例需要 Node 和 Chrome，可用 `CHROME_BIN` 指定浏览器。`tests/web-roundtrip.mjs` 和 `tests/web-pi-fixture.mjs` 由回归测试调用。

## 项目结构与修改入口

| 改动 | 入口 |
| --- | --- |
| CLI、列表状态、选择与导航 | `src/lib.rs`（`src/main.rs` 和 `src/bin/pis.rs` 都调用它） |
| tmux 窗口启动、切换、追踪 | `src/tmux.rs` |
| 终端主界面、Markdown、会话切换器 | `src/ui.rs`、`src/ui/switcher.rs` |
| 浮层入口、工作区浏览、产物提取 | `src/popup.rs`、`src/popup/workspace.rs`、`src/artifacts.rs` |
| 会话文件、索引与预览 | `src/session.rs`、`src/worker.rs` |
| Pi 启动及扩展加载；`/back`、`/add`、自动命名 | `src/ops.rs`；`extensions/back.ts`、`extensions/auto-name.ts` |
| Web API、窗口状态与 Pi 进程桥接 | `src/web.rs`、`extensions/web-bridge.ts` |
| 局域网 HTTPS、配对、会话列表与历史 API | `src/web/lan.rs` |
| 手机网页 / 本机调试网页 | `src/web/lan.html` 和 `src/web/workbench.js` / `src/web/index.html` 和 `src/web/app.js` |
| 回归测试、设计原型、旧版对照 | `tests/`、`docs/`、`legacy/`；后两者不是运行时代码 |

## 容易踩坑

- `pis` 用独立的 tmux 服务；调试它用 `tmux -L pis`。不要为了验证改动杀掉用户的 tmux 服务或正在运行的 Pi。
- 替换二进制不会更新已经运行的管理器或 Pi 窗口；仅退出前台再进入可能仍会连回旧管理器。验证新版时优先走隔离测试。扩展改动需要由新版 `pis` 启动新的 Pi 窗口。
- `/add` 应在同一工作目录新开窗口，不中断旧会话；不要覆盖 Pi 原生 `/new`。切换列表的 `Running` / `History` 表示窗口是否已打开，转圈和对勾表示回复状态。
- 手机入口是管理页的 `Ctrl+k`，不是本机调试用的 `--web PORT` / `--web-url`。旧版已经打开的 Pi 不会自动获得桥接扩展。配对弹窗按 `Esc` 只隐藏界面，按 `s` 才停止服务并撤销连接。不要把局域网服务转发到公网。
