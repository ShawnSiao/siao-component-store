# 公共组件清单

## 当前清单

- `common.windows-x86_64.json`：当前产品清单使用的 v1 公共清单，仍包含尚未取得固定分发包证据的 Whisper runtime 条目。
- `common.verified.windows-x86_64.v2.json`：common v2 正式清单，只包含已核验固定分发 URL、下载大小、下载 SHA-256 和安装后文件哈希的组件。
- `component-admission.v1.json`：common v2 的逐组件准入分类、共享收益依据和复审触发条件。
- `siao-vplay.catalog.v2-transition.json`：基于 common v2 的 SiaoVPlay 过渡需求清单，暂不要求 Whisper runtime。

common v2 目前包含：

- yt-dlp；
- FFmpeg Windows x64 LGPL shared；
- Whisper VAD；
- Whisper tiny、base、small 模型。
- Whisper CPU、Whisper Vulkan（正式身份 `1.9.1-siao.1`，runtime ID 为 `siao-whisper-cpu`、`siao-whisper-vulkan`）。

FFmpeg v2 条目保留归档顶层目录，`artifact.files` 和 entrypoint 路径均包含该目录名；这是当前解包器不执行目录剥离时的明确安装语义。所有大型归档统一发布在 `ShawnSiao/siao-components` 的不可变 Release 中。

`siao-cut.catalog.json` 和 `siao-vplay.catalog.json` 保留为历史 v1 适配 fixture；正式产品执行路径必须加载 common v2 并通过各自的 ComponentKey requirements。
SiaoVPlay v2 过渡路径使用 `siao-vplay.catalog.v2-transition.json`，完整产品切换和跨产品验收按发布顺序单独进行。

新增或升级 common catalog 组件时，必须同步更新准入记录并运行：

```powershell
python tools/validate-component-admission.py
```
