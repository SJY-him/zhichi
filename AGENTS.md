# 咫尺交付约定

- 完成用户要求的代码修改并验证后，直接提交本次相关改动，推送到 origin/main 并打包。沿用主分支，无需另建分支。
- iPad 端通过 GitHub Actions 的 Build Zhichi iPadOS IPA 工作流打包。先核对推送触发的运行，避免重复触发。跟进到结束，核对提交和产物，返回 IPA 下载链接。
- Windows 端更新沿用 dist/zhichi-host-win.exe，保留原配置。构建时使用 scripts/build-win.ps1 中的工具链。
- iPad 新功能的操作入口统一放在连接后的会话设置里。主机列表和编辑页仅用于连接与管理主机。
