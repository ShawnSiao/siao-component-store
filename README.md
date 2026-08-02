# Siao Component Store

Siao Component Store 是面向 SiaoCut、SiaoVPlay 及未来本地优先产品的共享组件协议与 Rust 核心库。

本仓库当前只实现第一批基础能力：

- 固定组件清单和消费者需求清单；
- 共享根目录与本地 manifest；
- 已有文件或目录的登记；
- 文件 SHA-256 和多文件 manifest 校验；
- 已验证组件的路径解析；
- SiaoCut、SiaoVPlay 的协议示例。

当前不包含：

- 产品 UI 或 Tauri 适配层；
- FFmpeg、Whisper、模型或其他大型二进制文件；
- 下载、断点续传、原子安装和根目录迁移实现；
- SiaoSee 接入代码。

## 开始阅读

1. [协议说明](docs/protocol.md)
2. [研发规范](CONTRIBUTING.md)
3. [固定组件身份](docs/component-ids.md)
4. [公共组件清单](catalogs/common.windows-x86_64.json)
5. [SiaoCut 需求清单](catalogs/siao-cut.catalog.json)
6. [SiaoVPlay 需求清单](catalogs/siao-vplay.catalog.json)
7. [demo-consumer](examples/demo-consumer/src/main.rs)

## 本地检查

```powershell
cargo fmt --all -- --check
cargo test --workspace --all-targets
cargo clippy --workspace --all-targets --all-features -- -D warnings
python tools/validate-catalog-schemas.py
pwsh -File tools/check-public-boundary.ps1
git diff --check
```
