# 公共组件清单

## 当前清单

- `common.windows-x86_64.json`：当前产品清单使用的 v1 公共清单，仍包含尚未取得固定分发包证据的 Whisper runtime 条目。
- `common.verified.windows-x86_64.v2.json`：v2 过渡清单，只包含已核验固定分发 URL、下载大小、下载 SHA-256 和安装后文件哈希的单文件组件。

v2 过渡清单目前包含：

- yt-dlp；
- Whisper VAD；
- Whisper tiny、base、small 模型。

FFmpeg 和 Whisper CPU/Vulkan runtime 暂不列入 v2 过渡清单。FFmpeg 需要先确定归档顶层目录的安装语义；Whisper runtime 需要取得对应构建产物的固定分发证据。

产品清单仍引用 v1 公共清单。产品接入和跨产品验收不属于当前阶段。
