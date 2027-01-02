# Postman GPUI 使用指南

[项目首页](../README-zh.md) · [English guide](guide.md)

从 **Home** 进入 **HTTP**，可以发送单个请求、查看响应。进入 **Flows**，可以串联请求、
检查响应并复用结果。切换页面会保留本次会话中的草稿、响应和运行中的任务。
桌面应用和 CLI 执行时都会访问真实服务。

## 安装

从 [GitHub Releases](https://github.com/847850277/postman-gpui/releases) 选择 macOS、Windows 或 Linux 安装包。
在 Windows 上也可以[用 WinGet 安装桌面端](installation.md#windows)。
系统要求、签名提示、`SHA256SUMS` 校验和独立 CLI 安装步骤见[安装指南](installation.md)。
本指南介绍当前源码的功能。请对照所下载版本的发布说明与构建信息确认可用功能。

### 桌面端更新

应用启动时会在后台检查 GitHub 正式版。点击状态栏的 **Check for updates** 或
**Update available** 可查看发布说明。**Skip this version** 会隐藏该版本的启动提醒，
手动检查仍能找到它。启动前设置 `POSTMAN_GPUI_DISABLE_UPDATES=1` 可禁用更新请求。

**Update now** 使用同一版本的 `SHA256SUMS` 校验下载。点击 **Install and restart** 后按提示
处理未保存的修改。可写的 macOS 应用包和 Linux AppImage 支持原地更新。Windows 使用当前用户的
NSIS 安装程序。在 macOS 应用包外运行时，点击 **Download .app.zip**，解压到“应用程序”。
Linux 非 AppImage 用户可点击 **Download .deb**，用包管理器安装。其他格式可在 **Open release** 查看。

## 桌面 HTTP 功能

1. 打开 **Home → HTTP**，选择 GET、POST、PUT、PATCH、DELETE、HEAD 或 OPTIONS，输入完整 URL。
   可用 `GET https://httpbingo.org/get?q=hello` 试用公开的回显服务。
2. 编辑 **Params** 和 **Headers**，可使用重复键。禁用行和 Description 备注只保留在草稿中。
   选择 Basic、Bearer 认证，或手动输入认证请求头。
3. 在 **Body** 中选择 None、JSON、Raw、URL encoded、Form-data 或 Binary，各模式分别保留草稿。
   七种方法都支持请求体。空 Raw 表示显式发送空请求体，None 表示没有请求体。
4. 在 **Options** 设置超时与重定向策略。编辑时可直接点击 **Send**，发送中可点击 **Cancel**。
   后续编辑不影响已发出的请求。
5. 查看状态、响应头、Cookie 和重定向。**Pretty** 格式化 JSON，**Raw** 支持换行显示。
   可在只读查看器里复制选区，或用工具栏复制完整原始正文。

**Import** 预览一条 [POSIX cURL 命令](curl.md)，导入后新建未发送的标签。
**Code → Copy code** 复制实际请求内容，包括显式填写的凭据。

### 保存、搜索与回放

- **Save**（Cmd/Ctrl+S）为请求命名并保存，未完成的请求也可保存。发送不会清除未保存标记。
  重启后从 **Home → Saved requests** 或搜索重新打开[已保存请求](saved-requests.md)。
- Cmd/Ctrl+K 搜索打开的标签、已保存请求和历史记录。Cmd/Ctrl+Shift+F 打开 **History**。
  回放会恢复请求和已有的响应预览，不会自动发送。确认 **Clear…** 后会清除所有历史，
  包括筛选隐藏的条目。已保存请求和打开的草稿不受影响。Cmd/Ctrl+/ 查看快捷键，Esc 关闭顶层弹窗。
- 拖动请求与响应区的分隔线可调整大小，双击重置，按 Enter 打开 **Panel sizes**。
  布局可选自动或上下排列。应用会记住分屏偏好和侧栏的主题选择。

### 环境

HTTP 和 Flows 共用 **Settings…**。点击 **Create environment…**，输入唯一名称和完整的
HTTP(S) 基础地址。地址可含路径，不能含凭据、查询参数或片段。

保存或切换环境时，应用先写入 `environments.json`，再替换匹配的 HTTP 草稿中的基础地址，
保留路径、查询参数顺序和重复项。受影响的已保存请求会标记为未保存。无关 URL、发送中的请求、
历史记录和 Flow 字面量 URL 不变。保存失败可重试，配置损坏可修复后重新加载。

## 原生 Flow 编辑器

纯 HTTP 流程也使用 Flow DSL v2（`schema_version: 2`）。通过 **Flows → New flow** 命名并创建流程，
再选 **Add step → New HTTP request**。在 YAML 预览中，`kind: http`、`method` 和 `url` 都写在步骤下。

用 **Open…**（Cmd/Ctrl+O）打开 [HTTPBingo 示例](../crates/postman-flow/examples/flows/httpbingo_minimal.http.yml)。
第一步提取 UUID，第二步在 URL 和 JSON 请求体中复用它。运行前请核对目标地址，
也可覆盖 `host` 改用兼容的本地服务。

### 编辑步骤

在画布上选择节点。窄窗口可用 **Choose flow** 和 **Canvas / Details** 切换视图。
各步骤独立保留文本、错误、选区和撤销历史。

- **Request** 编辑名称、方法、URL 和请求头。Literal 模式将 `{{token}}` 作为普通文本。
  在 Expression 模式中，用 `{"concat":[{"input":"base_url"},{"literal":"/post"}]}` 拼接 URL。
  字面量请求头按第一个冒号分隔，保留重复项和空值。只有能无损转换时才能切回 Literal。
- **Body expression** 接受 `none`、`json`、`json_template`、`raw`、`url_encoded` 和 `file`。
  例如 `{"kind":"json","value":{"literal":{"enabled":true,"count":3}}}` 保留布尔和数值类型。
  **Run condition** 接受 JSON 格式的 `when` 表达式，清空即可移除条件。
- **Checks** 添加状态码断言（100–599）。**Exports** 为提取值命名，路径可用 `$.json.id`
  或 `$.items[0].id`。名称在步骤内须唯一，不支持通配符和过滤器。机密值请标为 **Sensitive**。
- 在可编辑的 HTTP 流程中，**Move step up/down** 改变执行顺序。确认 **Remove step** 会一并删除嵌套步骤。
  方向键用于切换选中节点。变量提示显示已声明的输入和前序导出。移动、重命名或删除不会自动修复引用，
  可用 **Check** 定位失效引用。

### 将 HTTP 请求复制到 Flow

在 HTTP 点击 **Add to flow**，选择或新建流程，再点 **Add and open flow**。
也可从流程中选择 **Add step → From open HTTP requests**。确认前若源请求变化或关闭，
请重新打开对话框。复制不会发送请求，新步骤与源标签、已有响应和进行中的 Send 相互独立。

步骤保留实际 URL、启用的请求头（包括认证）、请求体、超时与重定向设置。
看起来像模板的文本仍是字面量。Binary 需要绝对 Unicode 路径，仅复制引用。
Form-data、非空白的 Scripts 或 Tests，以及无效 URL、请求头或 JSON 会阻止转换。
备注、非当前模式的草稿和会话 Cookie 不会写入步骤。

### 输入定义与运行覆盖值

在 **Inputs → Definitions** 声明名称、可选默认值和敏感标记。没有默认值的输入为必填项。
Text 原样保留 `00123` 这样的字符串。JSON 保留类型，包括 `null`、`false`、`0`、数组和普通对象。
有关 `literal` 和 `typed` 这两种保留写法，参见[升级清单](#从-v1-手动升级-http-流程到-v2)。变量提示只显示名称。

**Run inputs** 优先使用显式 **Override**，其次为已声明的 `base_url` 使用所选环境地址，
最后使用默认值。**Reset** 恢复继承。空 Text 表示空字符串。缺少必填值或 JSON 格式错误会阻止运行。
覆盖值仅在本次会话有效，不修改文档。离开编辑区域后，已显示的敏感输入会再次隐藏。

### Check 校验与只读 YAML

**Check** 和 Console 的 `check` 都会编译文档，期间不发送请求、不查询数据库、不读取请求体文件。
缺少运行参数或覆盖值有误仍可通过文档校验。文档字段无效时，编辑器保留输入原文，文档保留上次有效值。
隐藏的草稿错误也会阻止校验、运行和文件写入。在 Logs 中用 **Locate** 定位字段。
修改文档后需重新校验，更新过期诊断。

**Canvas / YAML** 预览已应用的文档。**Copy YAML** 复制序列化文本，不会保存。
有未应用的编辑时，已有预览标为过期并禁用复制。可序列化的文档即使有编译错误也能预览和保存。

### 多域 Flow 文件

打开 [v2 示例](../crates/postman-flow/examples/multi_domain) 可组合 HTTP、SQL 和事务。
通过 **Datasources…** 加载[数据源配置](../crates/postman-cli/README.md#datasource-profiles-and-reports)，
供本次会话后续运行使用。加载时不会连接数据库。SQLite 相对路径以配置文件所在目录为基准，
MySQL 和 PostgreSQL 须在 `url_env` 与 `url` 中二选一。含 SQL 的流程开始执行前，须提供匹配且权限足够的配置。

[PostgreSQL 账户验证示例](../crates/postman-flow/examples/multi_domain/accounts.flow.yaml)
通过 `:id::bigint` 绑定 HTTP 返回的账户 ID。在[主机配置](../crates/postman-flow-mcp/examples/postgres.yml)
中用 `url_env` 引用环境变量 `ACCOUNTS_DATABASE_URL`。请使用最小权限角色和可信的
`search_path`，远程连接请指定 `sslmode=require`。回滚 SQL 事务无法撤销 HTTP 请求或已提交的操作。

可在表单中编辑受支持的内联 HTTP 字段。修改 SQL、事务、带锚点或复杂的步骤时，请编辑源文件后重新打开。
编辑器无法调整步骤顺序时也可这样操作。未知步骤类型可以保存和导出，但会阻止整个文档的 Check 和 Run。

### 运行、取消与查看结果

**Run** 编译当前草稿并使用此时的输入和设置，无须先保存。每个流程同一时间只能有一个运行任务，
后续编辑在下次运行时生效。Flow 与 HTTP 共享会话 Cookie，流程步骤不写入 HTTP 历史。
**Cancel** 停止当前请求或等待，并跳过后续步骤。取消无法撤销服务器已收到的操作。

在画布或流程库按 Cmd/Ctrl+Enter 运行或取消，在 **Console** 则提交命令。
可用 `help`、`check`、`run`、`stop`、`logs`、`steps`、`outputs`、`clear`。
上下键调出历史命令，Tab 补全唯一前缀。Clear 清除日志，保留结果。

- **Logs** 显示进度和诊断。即使收到非 2xx 响应也可能显示 **Succeeded**。
  如需指定响应状态，请添加状态码断言，例如 200。
- **Steps** 显示耗时、检查、提取值和嵌套循环迭代。**Request** 展示解析后的请求，不含自动添加的
  请求头、会话 Cookie 和后续重定向请求。**Response** 展示最终响应。Esc 返回上一级。
  旧文档版本的结果禁用 **Locate**。
- **Outputs** 保留最终值的类型。**Completed with errors** 可保留声明的输出。
  运行失败或取消时保留已有步骤详情，不发布最终返回值。
- 默认复制脱敏 JSON。**Show sensitive values** 可显示本次运行中可用的原值。
  **Copy original** 或复制原文选区可能泄露敏感信息。重新运行会重置开关，已省略的内容无法恢复。
  自定义机密值请显式标记为敏感。

### Flow 文件与未保存保护

- **Save**（Cmd/Ctrl+S）首次保存时选择路径。**Save as…**（Cmd/Ctrl+Shift+S）切换关联文件。
  **Export…** 写入副本，保留关联路径与保存状态。新建的 HTTP 草稿保存为 v2 YAML，
  默认建议使用 `.flow.yml` 后缀。文件版本由文档中的 `schema_version` 决定，与文件名无关。
- 重新打开 v2 草稿时，只有编辑器能逐字节还原整个文件，才可继续添加、移动或删除步骤。
  即使只添加注释或调整格式，也可能使这些操作不可用。此时可用表单修改受支持的字段，
  其他源码和注释会保留。如需调整结构，请直接编辑源文件。
- 文件被外部修改时，可明确选择 **Replace file**，或取消后用 **Save as…** 保留两个版本。
  重启后用 **Recent flows…** 打开已保存路径。移除条目不会删除文件。索引损坏可修复后点击 **Reload**。
- 请求体文件在执行时读取。相对路径以进程工作目录为基准。另存和导出不改写路径。
- 关闭已修改的请求或流程、关闭窗口或退出时，可选择 **Save / Discard changes / Cancel**。
  保存失败保留草稿，保存期间的新编辑仍标为未保存。即使已保存，关闭运行中的流程也需选择
  **Stop and close**。取消关闭会保留运行任务。

## 本地数据与隐私

[本地应用数据目录](installation.md#local-application-data) 中，`requests.sqlite3` 存放已保存请求，
`request-history.sqlite3` 存放已完成的 HTTP 请求。**两个数据库均未加密**。历史会自动记录发送时的
URL、查询参数、显式请求头（含 Authorization、AppToken 和 Cookie）、请求体或文件引用及请求选项。
取消请求和传输失败不写入历史。响应预览会限长并脱敏。重启后不会恢复会话 Cookie。

Flow YAML 以明文保存显式凭据和敏感默认值。运行覆盖值、环境解析值、配置中的数据源凭据、
日志与结果不写入 YAML。`recent-flows.json` 保存路径和名称。分享文件或剪贴板内容前请检查敏感信息。

## 当前限制

- 响应查看器缓冲文本，暂不支持原始字节查看、原子保存响应或增量显示流式进度。
- 应用中的 Flow YAML、API 和循环配置、非状态码检查均为只读。
  请用 CLI 或 MCP 服务校验或运行[含文件引用的流程](../crates/postman-flow/README.md#local-file-composition-v1-and-v2)。
- cURL 转换中的文件和 multipart 请求体仅支持导出。
- 未保存草稿没有自动保存或崩溃恢复功能，退出前请保存。

## Flow DSL、CLI 与 MCP

纯 HTTP、纯 SQL 和混合流程都使用 [Flow DSL v2](../crates/postman-flow/README.md)。
[postman-g](../crates/postman-cli/README.md) 也支持纯文本 `.http` 文件。
[编辑器 Schema](../crates/postman-flow/flow-v1.schema.json) 沿用原文件名，`schema_version: 2` 选择 v2 分支。
在仓库根目录执行以下命令即可离线检查[八个 HTTP 示例](../crates/postman-flow/examples/flows/)，
无需配置数据源，也不会发送请求。

```sh
postman-g check crates/postman-flow/examples/flows/
```

[安装 CLI 并接入客户端](installation.md#connect-an-mcp-client)后，客户端通过 `postman-g mcp --root <DIR>`
启动 [stdio 服务](../crates/postman-flow-mcp/README.md)。服务提供三个工具。先用 `schema {}`
获取当前启用域的 v2 Schema，再用 `check` 离线校验，只有 `run` 会执行流程。
默认可向本机能访问的 HTTP 和 HTTPS 地址发送请求。通过 `--datasources FILE` 配置 SQL 连接，
用 `--policy FILE` 限制访问范围，或用 `--disable-run` 关闭执行。

### 从 v1 手动升级 HTTP 流程到 v2

v0.1.9 计划停止支持 v1。CLI 没有 `migrate` 子命令，请手动修改 YAML，同时检查循环体和引用的文件。
可参考[完整文档对照](../crates/postman-flow/README.md#upgrading-http-flows-from-v1-to-v2)和下表。

| 检查项 | v1 | v2 |
| --- | --- | --- |
| 版本 | `schema_version: 1` | `schema_version: 2` |
| 内联步骤 | `{id: ping, request: {kind: http, method: GET, url: {literal: https://httpbingo.org/get}}}` | `{id: ping, kind: http, method: GET, url: https://httpbingo.org/get}` |
| 调用 API | `request.kind: api` | 把 `kind: http`、`api` 和 `bindings` 写在步骤下，保留 `apis.<id>.request`。 |
| 循环 | 可省略限制值 | 两种循环都要写 `max_iterations`，`repeat_until` 还要写 `interval_ms` 和 `timeout_ms`。 |
| 输入默认值和覆盖值 | `{literal: 42}` 和 `{typed: hi}` 都是普通对象 | v2 为这两种单键对象保留了特殊含义。`{literal: 42}` 会解包为整数 `42`，`{typed: hi}` 会因 `hi` 不符合类型化值格式而报错。要保留原对象，请分别写成 `{literal: {literal: 42}}` 和 `{literal: {typed: hi}}`。 |
| 数值 | `calc` 使用 `f64`，接受数字字符串 | `calc` 使用 Decimal 运算，只接受 Int 或 Decimal。结构化 HTTP JSON 把 Decimal 编码为字符串。编号保留引号，断言时核对响应类型。 |
| 敏感信息 | 显式标记 | 保留敏感标记。敏感名称、输入和条件也会把敏感性传递给派生输出。 |
| 内置变量 | 可覆盖 | 重命名与保留名称 `$timestamp`、`$timestamp_ms`、`$uuid`、`$guid`、`$randomInt` 冲突的绑定。 |
| `on_error: continue` | 跳过本轮剩余步骤 | 本轮后续步骤仍可执行恢复操作。用 `iteration_failures` 保护有副作用的步骤。批次完成但有失败记录时，结果为 `completed_with_errors`。 |

对修改后的入口文件执行 `postman-g check`，按诊断修复后再运行。
[CLI JSON 报告](../crates/postman-cli/README.md#flow-return-values)中的 `SuiteReport.schema_version`
表示报告格式版本，当前为 **1**。Flow 文档版本仍填 **2**。

## 从源码构建

桌面应用要求 **Rust 1.100+**。仓库的 `rust-toolchain.toml` 和 CI 均固定使用 **Rust 1.100.0**。
Linux 用户请先安装[构建依赖](installation.md#linux)。

桌面应用与原生测试唯一的直接 UI 依赖是 **GPUI Kit 1.0.0**。默认特性 `gpui-pre` 选用官方
`gpui` 和 `gpui_platform` 0.3.0。保留默认特性，通过 `gpui_kit` 导入 API，仅在开发依赖中启用
`test-support`。升级时同步更新两处版本和 `Cargo.lock`。用 `cargo tree --locked -d` 排查不兼容的
运行时版本，并通过[发布校验](releasing.md#publish-a-release)检查生产构建的平台特性。

Kit 提供 Root 并异步打开窗口。请保留该任务，直到它返回窗口和视图。应用在首帧绘制完成后注册
退出处理程序并启动更新检查。在仓库根目录运行以下命令。资源检查会加载内嵌字体。

```bash
cargo run --locked
cargo run --locked -- --verify-runtime-assets
cargo fmt -- --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-targets --all-features
python3 -m unittest discover -s scripts/tests -v
```

[编辑器回归检查](editor-state.md#regression-checks)中的 `ui_kit` 验证默认图标和应用图标。
专项测试准备见[请求场景](../tests/cases/README.md)、[Flow E2E 测试](../crates/postman-flow-e2e/README.md)
和[独立的模糊测试工作区](../fuzz/README.md)。[HTML 原型](../prototypes/README.md) 使用模拟响应。
另见[冒烟清单](release-smoke-test.md)和[更新日志](../CHANGELOG.md)。

## 许可证

[MIT](../LICENSE)
