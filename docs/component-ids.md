# 固定组件身份

本文档是固定组件清单的可读索引。具体版本、变体、来源、许可证、大小和哈希以
catalogs/common.windows-x86_64.json 为唯一来源，本文档不复制哈希值。

身份匹配必须同时使用 componentId、version 和完整 variant。不能根据文件名、目录名
或相近版本字符串推断兼容性。

| 组件 | 版本 | 变体 | 消费者 | 能力摘要 |
| --- | --- | --- | --- | --- |
| ffmpeg | 8.1 | windows / x86_64 / lgpl-shared | SiaoCut、SiaoVPlay | media_decode、media_encode、media_probe |
| yt-dlp | 2026.06.09 | windows / x86_64 | SiaoCut、SiaoVPlay | url_import |
| whisper-runtime | 1.9.1-siaocut.1 | windows / x86_64 / cpu | SiaoCut、SiaoVPlay | 转写、原媒体时间轴 VAD、运行时元数据 |
| whisper-runtime | 1.9.1-siaocut.1 | windows / x86_64 / vulkan | SiaoCut、SiaoVPlay | CPU 能力、GPU 加速；当前为可选需求 |
| whisper-vad | 6.2.0 | windows / x86_64 / silero-v6.2 | SiaoCut、SiaoVPlay | vad |
| whisper-model | 1 | windows / x86_64 / tiny | SiaoCut | transcription_model；当前为可选需求 |
| whisper-model | 1 | windows / x86_64 / base | SiaoCut、SiaoVPlay | transcription_model；当前为可选需求 |
| whisper-model | 1 | windows / x86_64 / small | SiaoCut、SiaoVPlay | transcription_model；当前为可选需求 |

当前清单只定义 Windows x86_64 变体。SiaoSee 尚未注册消费者，也不在本批接入范围内。
