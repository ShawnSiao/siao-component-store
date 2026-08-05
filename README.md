# Siao Component Store

Siao Component Store 是面向 SiaoCut、SiaoVPlay 及未来本地优先产品的共享组件协议与 Rust 核心库。

本仓库提供共享组件 Store 的 Rust 核心、catalog 数据 crate 和协议清单：

- 固定组件清单和消费者需求清单；
- 共享根目录与本地 manifest；
- 已有文件或目录的登记；
- 文件 SHA-256 和多文件 manifest 校验；
- 已验证组件的路径解析、原子 `resolve_and_acquire` 和 lease；
- 安装、暂停、继续、取消、verify、迁移和异常恢复；
- SiaoCut、SiaoVPlay 的 catalog 数据与双消费者生命周期测试。

当前不包含：

- 产品 UI 或 Tauri 适配层；
- FFmpeg、Whisper、模型或其他大型二进制文件；
- SiaoCut、SiaoVPlay 之外的产品接入代码；
- SiaoSee 接入代码。

## 开始阅读

1. [协议说明](docs/protocol.md)
2. [研发规范](CONTRIBUTING.md)
3. [固定组件身份](docs/component-ids.md)
4. [公共组件清单](catalogs/common.windows-x86_64.json)
5. [v2 过渡公共清单](catalogs/common.verified.windows-x86_64.v2.json)
6. [SiaoCut 需求清单](catalogs/siao-cut.catalog.json)
7. [SiaoVPlay v2 过渡需求清单](catalogs/siao-vplay.catalog.v2-transition.json)
8. [catalogs data crate](crates/siao-component-store-catalogs/src/lib.rs)
9. [demo-consumer](examples/demo-consumer/src/main.rs)

Whisper CPU/Vulkan 的共享 v2 身份统一为 `1.9.1-siao.1`、`siao-whisper-cpu` 和
`siao-whisper-vulkan`。旧 `siaocut` identity 只保留为 legacy 迁移证据，不得静默
重命名为共享组件。

## 本地检查

```powershell
cargo fmt --all -- --check
cargo test --workspace --all-targets
cargo clippy --workspace --all-targets --all-features -- -D warnings
python tools/validate-catalog-schemas.py
pwsh -File tools/check-public-boundary.ps1
git diff --check
```
