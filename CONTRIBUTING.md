# 研发规范

本规范适用于 Siao Component Store 的协议、核心库、清单和未来产品适配层。目标是保持架构边界清晰、需求可验收、实施顺序可追踪，并控制公开仓库中的信息范围。

## 架构原则

依赖方向固定为：

~~~text
schemas / catalogs -> siao-component-store-core -> product adapters
examples -> siao-component-store-core
~~~

- schemas 和 catalogs 负责协议数据定义。
- siao-component-store-core 负责组件身份、清单解析、位置配置、登记、校验和解析。
- product adapters 负责产品差异；适配层不能把产品业务反向带入核心库。
- examples 只用于验证公共 API，不承担产品逻辑。
- 核心库不依赖 Tauri、UI、产品仓库、下载服务或具体业务任务。

模块应按职责拆分。目录模型、哈希算法、Store manifest、位置配置和 Store 操作分别维护；跨模块交互使用明确的类型和函数参数，不使用隐式全局状态。

## 开发前置

开始编码前，必须完成需求和设计确认。最少包含以下内容：

| 项目 | 必须明确的内容 |
| --- | --- |
| 目标 | 要解决的问题和预期结果 |
| 范围 | 本批次包含的模块、文件和接口 |
| 非目标 | 明确不处理的功能、产品和发布动作 |
| 验收条件 | 可观察、可执行、可复现的完成标准 |
| 架构影响 | 依赖方向、数据流、状态变化和兼容性影响 |
| 任务顺序 | 前置条件、分批边界、每批交付物 |
| 风险与回滚 | 已知风险、失败处理和回滚方式 |
| 验证方式 | 测试、静态检查、样例、手工检查或外部门禁 |
| 发布分类 | 哪些内容可公开，哪些内容只能本地保存 |

需求、实现设计和任务拆分记录放在本机 docs/internal/、docs/working/ 或 docs/goal/，不进入远端仓库。缺少验收条件时，先补齐需求，不以「代码已经运行」替代需求确认。

## 实施顺序

每个任务按以下顺序推进：

1. 需求确认：确定目标、范围、非目标和验收条件。
2. 架构分析：确认模块归属、依赖方向、数据结构和兼容性。
3. 任务拆分：按依赖关系排列工作项，明确每个批次的验证门槛。
4. 测试设计：先确定正常路径、失败路径、边界条件和安全约束。
5. 分批实现：一次只完成一个可验证目标，不混入无关重构。
6. 分批验证：先运行局部测试，再运行 workspace 和静态检查。
7. 差异审查：检查变更依据、文件范围、敏感信息和文档发布边界。
8. 聚焦提交：一个提交只表达一个完整、可验证的变更单元。

任何阶段发现需求、架构或验收条件变化，都应先更新本机任务记录，再继续实施。

## 共享组件准入

新增或升级 common catalog 组件前，必须按 [`docs/component-admission.md`](docs/component-admission.md) 完成准入审查。审查针对完整组件键，不允许把同名但版本、variant、构建能力或许可证不同的资产视为同一组件。

- `shared` 适用于已经证明可长期跨产品复用的固定资产。
- `conditional` 适用于当前可共享、但需要在更新频率、构建契约或消费者变化时复审的资产。
- `product-local` 不得进入 common catalog。

每次 common catalog 变更必须同步更新 `catalogs/component-admission.v1.json`。校验器要求公共 catalog 中的每个组件键都具有唯一的准入记录。

## 编码规范

- 使用 Rust 2024 和 workspace 声明的 MSRV；统一运行 rustfmt 和 Clippy。
- 外部输入、文件系统、JSON 和清单数据必须经过边界校验，并返回可诊断的 Result 错误。
- 业务路径禁止使用 unwrap 或 expect。只有构造阶段已经证明的不变量才允许使用断言，并在代码中说明证明依据。
- 公共类型、函数和序列化字段要保持命名、错误语义和兼容性一致；协议字段变化必须同步更新 Schema、Rust 类型、清单样例和测试。
- 函数保持短小，模块保持高内聚；跨层调用、循环依赖、隐式共享状态和重复校验逻辑必须避免。
- 新增依赖前说明用途、替代方案、构建影响和运行时影响；不为方便调用而破坏模块边界。
- 注释只解释约束、原因、安全判断和兼容性处理，不重复代码表面含义。
- 路径、来源 URL、SHA-256、许可证、组件版本和消费者 ID 必须按协议校验，不能依赖文件名或目录名推断身份。
- 测试至少覆盖成功路径、失败路径、边界值和安全拒绝路径；涉及目录或哈希时使用可复现的小型夹具。

## 文档与公开范围

可以提交到远端的内容：

- 稳定的协议说明、Schema、公共 API 说明和用户可读文档；
- 不含秘密和本机路径的固定组件元数据；
- 可复现的测试代码、示例和 CI 规则；
- 本文件及其他面向协作者的公开研发规范。

不得提交或推送的内容：

- 产品内部需求、未确认方案、实现设计、会议记录和任务草稿；
- 私有仓库路径、用户数据、凭据、签名材料、下载缓存和真实大文件；
- 发布前的评审材料、临时调试输出和仅服务于单次实施的分析记录。

内部文件只能放在 docs/internal/、docs/working/、docs/goal/、design/internal/ 或 .local/，或者使用 .internal.md、.private.md 后缀。上述路径已加入 .gitignore，并由 tools/check-public-boundary.ps1 检查。不得使用 git add -f 绕过检查。

需要公开内部结论时，应先删除产品私密信息和实施细节，重新整理为稳定的协议、接口或用户文档，再单独审查。

## 提交前检查

~~~powershell
python tools/validate-catalog-schemas.py
python tools/validate-component-admission.py
pwsh -File tools/check-public-boundary.ps1
cargo fmt --all -- --check
cargo test --workspace --all-targets
cargo clippy --workspace --all-targets --all-features -- -D warnings
git diff --check
~~~

提交说明应包含变更目标。交付说明应分别列出变更依据、变更文件、验证结果和未完成的外部门禁。
