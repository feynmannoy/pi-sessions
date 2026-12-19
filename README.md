# pi-sessions

终端里的 Pi 会话管理器。启动时按更新时间加载「24 小时内」和「24–72 小时」两组会话。更旧的会话不会自动读取；移到列表末尾的 `Load more`，按回车才加载下一批。右侧后台生成最近 16 段对话的 Markdown 预览；快速切换会话时取消过时的预览。连续工具调用只显示名称和次数，技能调用隐藏展开的说明和本地路径。

预览将每条用户消息和助手回复分别框起，工具摘要留在框外（[设计稿](docs/design/preview-frame-options.svg)）。底栏使用浅绿配色，显示选中会话的模型、最近记录的上下文用量和列表位置。位置后有 `+` 表示还有历史会话未载入。模型窗口从 Pi 的本地离线模型列表读取；没有上限时只显示 token 数，不猜百分比。可用 `NO_COLOR=1` 关闭配色。

## 安装

通过 Cargo 从 GitHub 安装短命令 `pis`：

```sh
cargo install --locked --git https://github.com/feynmannoy/pi-sessions --bin pis
pis
```

如果 shell 找不到 `pis`，确认 Cargo 的 `bin` 目录（默认 `~/.cargo/bin`）在 `PATH` 里。想安装原命令名，把 `--bin pis` 改成 `--bin pi-sessions`。

也可以在克隆后的仓库里用 `cargo build --release --locked` 构建。`target/release/pis` 和 `target/release/pi-sessions` 功能相同，任选一个复制到 `PATH` 即可，不需要 Rust 或 Python 运行时。打开、新建和重命名会话需要 `pi`；`/back` 扩展已内置，不需要另外复制 `back.ts`。旧 Python 版保留在 [`legacy/`](legacy/) 作为对照；设计稿放在 [`docs/design/`](docs/design/)。

| 按键 | 操作 |
| --- | --- |
| `j` / `k` 或方向键 | 移动选择，跳过分组标题 |
| `gg` / `G` | 跳到第一条 / 当前已加载的最后一条会话 |
| `Ctrl+d` / `Ctrl+u` | 在左侧列表向下 / 向上跳约半屏 |
| `o` / `l` / 回车 | 在原项目打开选中的会话；选中 `Load more` 时载入下一批 |
| `a` | 弹窗确认后在当前会话的项目里新建；没有会话时用当前目录 |
| `r` | 在弹窗输入新的会话标题，回车保存，`Esc` 取消 |
| 空格 | 勾选或取消当前会话；`*` 表示已勾选 |
| `d` | 弹窗确认删除勾选项；未勾选时只处理当前会话。回车 / `Y` 移到废纸篓，`Esc` / `N` 取消；需要 `trash` 命令 |
| `PgUp` / `PgDn` | 翻动右侧预览 |
| `Esc` | 退出选择器 |
| Pi 内的 `/back` | 正常退出当前 Pi 实例，返回选择器 |

浏览和预览不会写入会话。重命名由 Pi 保存，完成后原地更新列表，不离开选择器。进入会话后也是原版 Pi，新会话按 Pi 的规则持久化。`/back` 仅在这个入口启动的 Pi 里加载；如果 Pi 正在工作，会等它空闲后再返回。它恢复磁盘上保存的会话，不接管其它终端内正在运行的 Pi。

默认读取 Pi 的会话目录，也可以通过 `pi-sessions --session-dir /path/to/sessions` 指定。如果从局域网另一台电脑访问，在 SSH 登录 Mac 后运行同一命令即可，无需开启 Web 服务。
