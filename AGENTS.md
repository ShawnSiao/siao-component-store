# Siao Component Store 仓库规则

## 范围

- 本仓库只保存产品无关的 Rust crate、协议 Schema、固定组件元数据和可复现测试夹具。
- 不复制或修改 SiaoCut、SiaoVPlay、SiaoSee 源码；产品接入在各自仓库完成。
- 当前阶段不引入 Tauri、后台服务、独立桌面应用或远程目录更新。

## 组件与数据

- 不提交 FFmpeg、Whisper、VAD、模型、yt-dlp、安装包、真实媒体、用户数据或本机凭据。
- 清单只保存来源、版本、许可证、大小、SHA-256、文件清单和能力元数据。
- 未验证的外部目录不能通过 `resolve` 满足可信依赖。
- 路径、压缩包和清单校验必须拒绝路径穿越、绝对路径和不受支持的文件类型。

## 变更与提交

- 一次提交只完成一个可验证的协议或实现单元。
- Schema 字段变化必须同时更新 Rust 类型、示例清单和兼容性测试。
- 提交前只暂存当前任务文件，运行格式检查、测试和差异检查。
- 未获得明确授权前，不创建远程仓库、不推送、不创建 PR。

## 验证

```powershell
cargo fmt --all -- --check
cargo test --workspace --all-targets
cargo clippy --workspace --all-targets --all-features -- -D warnings
git diff --check
```

大体积测试数据、候选包和下载缓存放在 E 盘或 W 盘，不放入 Git 工作区。
