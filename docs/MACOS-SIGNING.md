# macOS 更新与钥匙串授权

macOS 可按应用的指定要求（designated requirement）判断新版能否沿用某个钥匙串项目的授权。临时签名会随构建改变。固定自签证书配合同一应用标识，可以让不同版本的 Iris 满足同一要求。

从临时签名首次切换时，访问保存的凭据可能再次弹窗。确认请求来自可信的 Iris 后，可为相应项目选择“始终允许”。后续沿用同一身份时通常可免去重复授权。钥匙串锁定、上次仅允许一次、访问策略变化或换证时仍可能需要重新确认。Iris 不改写用户钥匙串的访问控制表，也不迁移或另存用户凭据。

自签版本未经 Apple 公证。此配置不会使 Gatekeeper 信任开发者，也不需要用户安装或信任根证书。正式签名继续使用 Developer ID 和公证流程。

## 发布配置

在隔离环境用 macOS 自带的 OpenSSL 生成独立的 RSA 3072 位密钥和一张自签 X.509 叶证书，设置 `CA:FALSE`、`digitalSignature` 和扩展用途 `codeSigning`。将这张证书和对应私钥导出为有强口令保护的单证书 PKCS#12。两种架构和后续版本复用这一份身份。不要复用更新清单的 Ed25519 密钥。

在仓库的 **Settings → Secrets and variables → Actions** 分别配置以下三项。

| 类别 | 名称 | 内容 |
|---|---|---|
| Secret | `IRIS_MAC_CONTINUITY_P12_BASE64` | 加密 PKCS#12 的单行 Base64 |
| Secret | `IRIS_MAC_CONTINUITY_PASSWORD` | PKCS#12 导出口令 |
| Variable | `IRIS_MAC_CONTINUITY_SHA256` | 公开的叶证书 DER 数据 SHA-256，64 个十六进制字符，大小写均可，不含冒号 |

通过受保护的输入渠道配置 Actions Secrets，不把签名材料或口令写入命令行、日志、仓库或构建附件。由发布负责人加密备份签名身份并分开保管口令，定期核对证书有效期。到期或泄露时暂停使用旧身份，更新全部三项并重新验收，在发行说明中告知用户可能需要重新授权。

## 安装时的复核

全量和增量包共用暂存目录的完整性检查。更新器在复用缓存时检查应用路径、可执行文件及 `codesign --verify --deep --strict` 结果。缓存不合格会重新获取。用户点击重启或手动定位更新包时，后台再次复核。失败则保留当前窗口，提供重试。替换助手复制后，在移动旧应用前还会验证副本。

本地代码签名检查验证的是包内签名覆盖的内容。发布来源由签名更新清单和下载摘要校验，钥匙串授权连续性另按以下步骤验收。

## 发布与验收

- 只有通过发布门禁且 `publish=true`、`mode=local` 的两项 macOS 打包作业才会接收新增的两项 Actions Secrets。三个值都为空时保留临时签名。只填部分、口令错误或指纹不符时停止打包。试跑、Windows 和 Developer ID 路径不使用这份身份。
- 在打包产物中核对应用内的 `compliance/package-manifest.json` 和外部 `*.build-manifest.json`。固定签名应记录 `signing=self-signed-keychain-continuity`、相同的小写 `signing_certificate_sha256` 和 `notarization=not-requested`。应用验证和发布说明生成步骤仅接收公开指纹。前者在 DMG 中复核应用并逐项与更新 ZIP 比较，后者核对两种架构的四份清单与已验证的摘要。
- 在隔离的 macOS 测试账户中用合成凭据验收。先让版本 A 获得持续授权，再用同证书、同应用标识的不同版本 B 更新，在钥匙串已解锁时检查能否静默读取。换用另一张签名证书后不得静默读取。不要用个人钥匙串或真实密码测试。
