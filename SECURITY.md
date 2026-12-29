# 安全政策 · Security Policy

## 报告漏洞

**请不要在公开 Issue、Discussions 或 PR 里报告安全问题。**

到 [Security → Report a vulnerability](https://github.com/Alpenl/iris/security/advisories/new) 用 GitHub 的私密漏洞报告提交。报告里请写明：

- Iris 版本和系统（macOS Apple 芯片 / Intel、Windows x64）；
- 问题的影响，例如沙箱逃逸、越权访问、凭据泄露、安装包或更新校验绕过；
- 复现步骤或概念验证；涉及插件时附上插件包或源码地址。

我们会尽快确认收到。修复发布后在 Security Advisory 中公开细节并致谢（除非你希望匿名）。

## 范围

本仓库负责播放器本体，以下问题都在范围内：

- Wasm 插件沙箱、权限审核与能力授权；
- 插件安装与自动更新的包校验（`SHA-256`、`api_version`、GitHub 来源校验）；
- 插件网络代理与网络策略（DNS、SSRF、IP 钉扎、重定向）；
- 客户端更新的签名与下载校验（Ed25519 清单签名、`SHA-256`）；
- 凭据库（macOS Keychain / Windows Credential Manager）与日志脱敏；
- 外部输入进入 mpv 的路径（文件名、URL、插件消息）。

某个插件自身的问题请通过发行者提供的私密渠道报告。可从插件详情、作者仓库或 [iris-plugins](https://github.com/iris-plugins) 核对来源。涉及 Iris 宿主或权限边界时，使用上方 Iris 私密入口。

## 支持的版本

只有最新 Release 接收安全修复。开启自动更新的用户会收到提示或在后台更新。

---

## Reporting a vulnerability

**Do not open a public issue, discussion or pull request.** File a private report via [Security → Report a vulnerability](https://github.com/Alpenl/iris/security/advisories/new) with the Iris version and platform, the impact (sandbox escape, privilege escalation, credential leak, package or update verification bypass) and reproduction steps. We acknowledge reports as soon as we can and publish an advisory with credit once a fix ships.

Iris covers the Wasm plugin sandbox and permission review, plugin package and update verification, the plugin network proxy and policy, client update signatures, the credential vault and log redaction, and how external input reaches mpv. For issues confined to one plugin, use its publisher’s private reporting channel. Check the plugin details, author’s repository or [iris-plugins](https://github.com/iris-plugins) for the source. Report issues affecting the host or its permission boundaries privately to Iris. Only the latest release receives security fixes.
