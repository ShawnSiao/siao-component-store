# 组件协议与核心 API

本文档描述协议数据和 core 0.2 API 的边界。协议只负责组件身份、来源、校验和路径解析，不负责产品功能、模型偏好或业务任务。

## 文件角色

### 公共组件清单

`catalogs/common.windows-x86_64.json` 保存固定组件定义。每个组件必须包含：

- `componentId`、`version` 和 `variant`；
- 组件类型、来源和许可证；
- 文件或目录的大小、SHA-256 和入口文件；
- 能力标签；
- 多文件运行时的文件清单和 `fileManifestSha256`。

当前清单只覆盖 Windows `x86_64`。产品清单引用相同的组件 ID、版本和变体，不复制完整组件定义。

### 消费者需求清单

`catalogs/siao-cut.catalog.json` 和 `catalogs/siao-vplay.catalog.json` 记录产品需要的组件能力。需求清单不代表组件已经安装，也不改变公共清单中的哈希。

`catalogs/siao-vplay.catalog.v2-transition.json` 是不包含 Whisper runtime requirement 的 v2 过渡需求清单。它只能与
`common.verified.windows-x86_64.v2` 通过 `CatalogBundle` 校验后使用，不能替代最终产品 catalog。

## 组件身份

组件身份由以下字段共同确定：

```text
componentId + version + variant + artifact.sha256/fileManifestSha256
```

`variant` 是字符串键值表。例如：

```json
{
  "platform": "windows",
  "architecture": "x86_64",
  "backend": "cpu"
}
```

不能根据文件名、目录名或版本字符串的相似程度判断兼容性。

`CatalogComponent::identity_hash()` 将完整组件 key、安装后大小和 artifact/file-manifest 哈希绑定。`CatalogDocument::digest()`
和 `CatalogBundle::digest()` 用于把 operation provenance 绑定到已验证的 catalog 内容。

## 组件来源

Store 只接受清单内的固定来源。清单中的 `source.url` 表示上游来源，v2 的 `artifact.distribution` 表示可获取的固定产物；最终可信条件仍是大小和哈希匹配。

Whisper CPU／Vulkan 运行时属于多文件、源代码构建的目录型组件。其可信条件是所有列出的文件通过校验，并且按以下规则计算的文件 manifest 哈希匹配：

```text
按 path 排序后，对每个文件拼接：path + NUL + sizeBytes + NUL + sha256 + LF
对完整 UTF-8 字节序列计算 SHA-256
```

目录实际文件集合必须与 `artifact.files` 完全一致，额外文件、缺失文件和符号链接都会使校验失败。
`artifact.sizeBytes` 等于文件清单中所有文件大小之和。

## Store manifest

`store-manifest.json` 是本机可变状态，不是远程来源清单。它记录已登记的组件、安装类型、路径、校验状态和消费者引用。

- `managed` 组件使用相对于共享根目录的 `relativePath`；
- `external` 组件使用用户指定的 `externalPath`，Store 不自动删除；
- `verified` 才能被 `resolve` 返回；
- `unverified` 和 `failed` 只能用于状态展示或后续重新登记。

`Store::open` 支持显式根目录和默认根目录发现。默认位置为：

```text
%LOCALAPPDATA%\Siao\component-store
```

根目录迁移、恢复和旧根清理由 Store 负责；产品 adapter 不直接修改 manifest、journal、lease 或 packages。

## 核心 API

```text
Store::open(config)
Store::list_components()
Store::list_installations()
Store::register_existing(component_ref, path, consumer_id)
Store::register_existing_for_consumer(component_ref, path, consumer_id)
Store::resolve_and_acquire(ResolveRequest::new(requirement, consumer_id))
Store::verify(component_ref)
Store::resolve(requirement)
Store::release_consumer(consumer_id, component_ref)
Store::remove_if_unused(component_ref)
```

`CatalogBundle::new(common, consumer)` 会校验 `baseCatalogId`、requirements、组件 identity 和 capabilities 是否一致。
`register_existing` 只登记已有文件或目录，不复制文件。
`resolve_and_acquire` 按「当前消费者已绑定的 verified managed → 已绑定的 verified external → 未绑定的 verified managed」顺序选择来源，
并原子创建 lease 和消费者引用；未显式登记的 external 不会被自动采用。`resolve` 只返回已经通过固定清单校验的入口路径，作为兼容 API 保留。

## 产品边界

- SiaoCut 继续负责 VAD 时间轴能力、后端选择、转写任务和历史快照；
- SiaoVPlay 继续负责媒体播放、URL 导入、转写任务和播放状态；
- 产品自己的模型偏好不写入共享 manifest；
- SiaoSee 当前不注册消费者，也不修改产品代码。
