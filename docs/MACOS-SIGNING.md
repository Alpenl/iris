# macOS 更新与钥匙串授权

> **当前工作流范围（Next 发布门禁）**：现行 [发行工作流](../.github/workflows/release-build.yml) 与 [打包工作流](../.github/workflows/release-package.yml) **仅允许 `mode=release`（Apple Developer ID + 公证、Windows Authenticode、Ed25519 更新签名密钥）组装候选与公开发布**；`mode=local` 强制禁止 `publish_release=true`（由 `scripts/test_macos_workflow.py` 锁定）、跳过 `candidate`/`publish` 作业且不接收 `IRIS_MAC_CONTINUITY_*` Secrets/Variable，所有 CI `mode=local` macOS 产物一律为临时签名（`ad-hoc-local-not-developer-id`）。下文记录的固定自签证书机制仅适用于维护者在受控隔离环境**手工本地调用** `scripts/release/package.py --mode local`、`scripts/release/verify_payload.py` 与 `scripts/release/release_notes.py --macos-local-note` 演练或验收历史 `0.0.x` 连续性签名链路；权威发布规则以 [发行规范](RELEASE.md) 和 [仓库自动化](AUTOMATION.md) 为准。

macOS 可按应用的指定要求（designated requirement）判断新版能否沿用某个钥匙串项目的授权。临时签名会随构建改变。固定自签证书配合同一应用标识，可以让不同版本的 Iris 满足同一要求。

从临时签名首次切换时，访问保存的凭据可能再次弹窗。确认请求来自可信的 Iris 后，可为相应项目选择“始终允许”。后续沿用同一身份时通常可免去重复授权。钥匙串锁定、上次仅允许一次、访问策略变化或换证时仍可能需要重新确认。Iris 不改写用户钥匙串的访问控制表，也不迁移或另存用户凭据。

自签版本未经 Apple 公证。此配置不会使 Gatekeeper 信任开发者，也不需要用户安装或信任根证书。正式签名继续使用 Developer ID 和公证流程。

## 本地演练配置

在隔离环境用 macOS 自带的 OpenSSL 生成独立的 RSA 3072 位密钥和一张自签 X.509 叶证书，设置 `CA:FALSE`、`digitalSignature` 和扩展用途 `codeSigning`。将这张证书和对应私钥导出为有强口令保护的单证书 PKCS#12。两种架构和后续本地演练版本可复用这一份身份。不要复用更新清单的 Ed25519 密钥。

手工运行 `scripts/release/package.py --mode local`、`scripts/release/verify_payload.py` 或 `scripts/release/release_notes.py --macos-local-note` 时，通过受保护的本地进程环境变量传入以下三项（`release-build.yml` 与 `release-package.yml` 不读取或透传这些变量）：

| 变量名 | 适用脚本 | 内容 |
|---|---|---|
| `IRIS_MAC_CONTINUITY_P12_BASE64` | `package.py --mode local` | 加密 PKCS#12 的单行 Base64 |
| `IRIS_MAC_CONTINUITY_PASSWORD` | `package.py --mode local` | PKCS#12 导出口令 |
| `IRIS_MAC_CONTINUITY_SHA256` | `package.py` / `verify_payload.py` / `release_notes.py` | 公开的叶证书 DER 数据 SHA-256，64 个十六进制字符，大小写均可，不含冒号 |

不要把签名材料或口令写入命令行参数、日志、仓库或构建附件。由发布负责人加密备份签名身份并分开保管口令，定期核对证书有效期。到期或泄露时暂停使用旧身份，更新全部三项并重新验收，在发行说明中告知用户可能需要重新授权。

## 安装时的复核

全量和增量包共用暂存目录的完整性检查。更新器在复用缓存时检查应用路径、可执行文件及 `codesign --verify --deep --strict` 结果。缓存不合格会重新获取。用户点击重启或手动定位更新包时，后台再次复核。失败则保留当前窗口，提供重试。替换助手复制后，在移动旧应用前还会验证副本。

本地代码签名检查验证的是包内签名覆盖的内容。发布来源由签名更新清单和下载摘要校验，钥匙串授权连续性另按以下步骤验收。

## 校验与验收

- **CI 工作流边界**：[release-build.yml](../.github/workflows/release-build.yml) 仅在 `mode=release` 且匹配标签上允许签名候选与发布审批，向 [release-package.yml](../.github/workflows/release-package.yml) 仅透传 Developer ID / 公证 / Authenticode 凭据；`mode=local` 下 `publish_release=true` 会立即被 `resolve` 拒绝，两项 macOS 打包作业始终使用临时签名。
- **本地脚本约束**：本地调用 `package.py --mode local` 时，上述三个环境变量全为空则保留临时签名；只填部分、口令错误或指纹不符时 `macos_identity.py` 立即失败停止。Windows 和 Developer ID（`--mode release`）路径不使用这份身份。
- 在打包产物中核对应用内的 `compliance/package-manifest.json` 和外部 `*.build-manifest.json`。固定签名应记录 `signing=self-signed-keychain-continuity`、相同的小写 `signing_certificate_sha256` 和 `notarization=not-requested`。`verify_payload.py` 与 `release_notes.py --macos-local-note` 仅接收公开指纹：前者在 DMG 中复核应用并逐项与更新 ZIP 比较，后者核对两种架构的四份清单与已验证的摘要。
- 在隔离的 macOS 测试账户中用合成凭据验收。先让版本 A 获得持续授权，再用同证书、同应用标识的不同版本 B 更新，在钥匙串已解锁时检查能否静默读取。换用另一张签名证书后不得静默读取。不要用个人钥匙串或真实密码测试。
