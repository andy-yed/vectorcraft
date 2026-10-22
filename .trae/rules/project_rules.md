# 项目规则 / Project Rules — vectorcraft

本文件记录在 vectorcraft 开发中应遵循的规则与回归命令。请在改动后按需运行对应测试。

## 回归测试命令（按功能分区）

### Trap / 陷印（补漏白·胀缩扩缩）

- 核心算法（明度判定、工艺预设、高反差收敛、细线/小字保护）：
  ```
  cargo test -p vectorcraft-doc trapping
  ```
  预期：5 passed。
- Trap 参数面板单测：
  ```
  cargo test -p vectorcraft-ui-egui panels::trap
  ```
  预期：1 passed。
- Trap 相关主库编译检查：
  ```
  cargo build -p vectorcraft-engine
  cargo build -p vectorcraft-ui-egui
  ```

> 默认工作流：`object.trap.auto` 全文档扫描（`scope:"document"`，无需选中），对“颜色叠在颜色上”的
> 边缘按明度一次性补偿，白底独立对象跳过；不满意处框选后用 Selection 模式 Auto 或 Spread/Choke/Both
> 局部微调。详见仓库根目录《陷印方案.md》落地记录。

### 注意：关于 `vectorcraft-engine` 的测试

`cargo test -p vectorcraft-engine`（不带参数的全量）会尝试编译若干集成测试目标
（`removed_font`、`color_settings`、`three_d_light_color` 等），这些目标在现有环境下
因 rlib 缺失 / `no_std` 问题**无法编译**，属于既有环境问题，**与具体功能改动无关**。

需要跑引擎单测时，请用 `--lib` 限定到库单测目标，避免触发集成测试编译：

```
cargo test -p vectorcraft-engine --lib
```

## MCP 服务器登记（让 Claude Code 读写操作 VectorCraft）

MCP = Model Context Protocol 开放标准；`vectorcraft-cli mcp` 以 stdio 进程方式把
VectorCraft 的绘图/编辑/导出能力暴露成 AI 可调用的工具。`claude mcp add` 只是把启动命令
写入 Claude Code 配置（等价于手改 mcpServers 配置 json），需要时按该命令拉起服务器进程。

### 本仓库源码开发版（先编译再登记）

```powershell
cd d:\work_space\vectorcraft
cargo build --release -p vectorcraft-cli
claude mcp add vectorcraft -- "D:\work_space\vectorcraft\target\release\vectorcraft-cli.exe" mcp
```

### 其余场景（选一）

- 官方已安装：`claude mcp add vectorcraft -- "C:\Program Files\VectorCraft\vectorcraft-cli.exe" mcp`
- 只看画面（需要先 `cargo run --release -p vectorcraft -- --control 7979`）：
  `claude mcp add vectorcraft-app -- "<cli>" mcp --connect 127.0.0.1:7979`
- 无头后台：`claude mcp add vectorcraft-headless -- "<cli>" mcp --headless`
- 限定文件范围：`claude mcp add vectorcraft -- "<cli>" mcp --automation-read-root <目录> --automation-write-root <目录>`

常用验证/管理：`claude mcp list`、`claude mcp remove vectorcraft`。
详细协议见 `docs/mcp.md` 与 `docs/control-protocol.md`。

## 通用规则

- 每个命令/操作应封装为一个 undo 步（`edit_counted`），如 `engine/src/cmd/overprint.rs` 与 `trap.rs`。
- 新面板需同时登记于 `crates/ui-egui/src/panels/mod.rs`（show/menu 分支）与
  `crates/ui-egui/src/state.rs` 的 `ICON_PANELS`（供 `window.panel` 打开）。
- 涉及印刷类功能（陷印/分色/叠印）的详细原则见仓库根目录《陷印方案.md》。
