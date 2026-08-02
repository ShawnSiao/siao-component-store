# 公共组件清单

## 当前清单

- `common.windows-x86_64.json`：当前产品清单使用的 v1 公共清单，仍包含尚未取得固定分发包证据的 Whisper runtime 条目。
- `common.verified.windows-x86_64.v2.json`：v2 过渡清单，只包含已核验固定分发 URL、下载大小、下载 SHA-256 和安装后文件哈希的组件。

v2 过渡清单目前包含：

- yt-dlp；
- FFmpeg Windows x64 LGPL shared；
- Whisper VAD；
- Whisper tiny、base、small 模型。

FFmpeg v2 条目保留归档顶层目录，`artifact.files` 和 entrypoint 路径均包含该目录名；这是当前解包器不执行目录剥离时的明确安装语义。Whisper CPU/Vulkan runtime 仍需要取得对应构建产物的固定分发证据。

产品清单仍引用 v1 公共清单。产品接入和跨产品验收不属于当前阶段。
