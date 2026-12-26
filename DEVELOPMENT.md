# 开发说明

产品方向见 [PRODUCT.md](PRODUCT.md)，视觉基调见 [DESIGN.md](DESIGN.md)。当前行为以 `src/`、`tests/`、`build.bat`、`update.json` 为准；这里只留代码和测试表达不了的规则。

## 构建与验证

- 默认验证：`cargo test --offline --locked`。
- CLI：`anque_video_converter.exe -h`、`formats`、`run`、`session` 等显式命令是正式功能，默认与 release 都编译，不依赖 `test-hooks`；完整手册见 [docs/CLI.md](docs/CLI.md)。CLI 只读 GUI 偏好（输出目录/并发/语言），不写配置；转码只经正式 `engine` 与 `worker`。
- 发行构建：`build.bat`。带 `test-hooks` 的可执行文件只允许 debug 构建（`target\debug\anque_video_converter.exe`）；`build.rs` 会让 release + `test-hooks` 直接编译失败，`target\release` 只存放正式发行构建。
- 捆绑的 FFmpeg、libmpv 只放 git 忽略目录；安装包内附仓库根目录的 MIT `LICENSE` 与 FFmpeg GPLv3 `FFmpeg-LICENSE.txt`；`dist\` 只输出 Windows 安装包，不复制或生成任何其他文件。
- 主程序必须静态链接 MSVC C 运行库（`.cargo/config.toml` 的 `target-feature=+crt-static`）；干净的 Windows 10/11 不自带 `VCRUNTIME140.dll`，安装包也不捆绑 VC++ Redistributable。改动后跑 `cargo test --offline --locked --test docs_contract` 锁定这一条。
- 主程序启动时先在子进程探测系统 OpenGL；低于 2.0（如 Hyper-V 默认显卡、远程桌面）时改用随包的 Mesa llvmpipe（`{app}\mesa`，由 `vendor/fetch_mesa.py` 获取），所以 `preview.rs` 不得静态 `#[link(name = "opengl32")]`，否则系统 OpenGL 会在兜底前被加载。安装器的任务页提供桌面快捷方式（默认勾）、开机自启（默认不勾），完成页默认勾选立即启动；卸载时由 `[Code]` 结束 `{app}` 下的进程后再删文件。

## 不可交易的边界

- 原文件只读，成片绝不覆盖已有文件。别为了让测试变绿放宽安全断言。
- 暂停只是当前进程里的冻结，不是磁盘检查点；不要宣传成跨重启续转或释放内存。硬件编码器冻结行为未全面验证。
- 唯一联网是更新：静态 HTTPS 清单，用户触发后再下载 exe。不要加入遥测、账号、上传或 GitHub API。
- 没有代码签名；更新信任来自 HTTPS 清单与 SHA-256，不要写成 Authenticode 验签。

## 发布（维护者）

1. 只改 `Cargo.toml` 的 `version`，让测试报出的同步点一起对齐（`update.json` 的 `version` 仍是不带 `v` 的 `x.y.z`；资产 `name`/`url` 按同一版本派生，`docs_contract` 会检查）。
2. 跑 `build.bat`，只得到 `dist\AnqueVideoConverter-v<version>-win-x64.exe`（`<version>` 是 `Cargo.toml` 里的版本号，不带 `v`）。Windows 安装包固定命名 `<产品名称>-v<版本号>-<平台>-<架构>.exe`：产品名称与平台标签的规范值定义在 `src\update.rs` 的 `INSTALLER_PRODUCT_NAME`/`INSTALLER_PLATFORM_TAG`，版本号只来自 `Cargo.toml`；Inno 的 `OutputBaseFilename=AnqueVideoConverter-v{#MyAppVersion}-win-x64`、`build.bat` 的期望路径、`update.json` 与应用内校验由契约测试锁成同一名字。
3. 创建 tag（如 `v1.1.2`）与 GitHub Release，只上传这一个安装包。不发布、不上传单文件独立版 exe（不要把 `target\release\anque_video_converter.exe` 作为 Release 资产），Release 也不挂许可证 txt。资产地址 `https://github.com/tiny-andr/anque-video-converter/releases/download/v<version>/AnqueVideoConverter-v<version>-win-x64.exe` 带版本号，发布后不复用。
4. 只用同一次最终构建产出的安装器计算 `sha256` 与 `size`，写进 `update.json` 的 `downloads.windows-x86_64`（`name` 为纯文件名，`url` 末段与 `name` 一致）；清单算完摘要后不再重编译或改写安装器。`update.json` 是应用自己的静态更新清单，不是 Tauri 配置；`version`、`channel`、`published_at`、三语 `notes` 与 `downloads` 都在这里维护。
5. 应用内更新只以安装器为载体：`src\update.rs` 校验 `name == installer_file_name(manifest.version)`、`url` 末段等于 `name`，流式下载并核对 `size`、`sha256`、`MZ`；启动前重算长度与 SHA-256，随后以 `/SILENT /NORESTART /WAITPID=<应用 PID> /RELAUNCH=1` 启动已验证安装器、写出一次性结果报告，应用走正常关闭路径退出。安装器在 `PrepareToInstall` 等该 PID 结束后才覆盖当前用户的安装文件，成功后按 `/RELAUNCH=1` 启动新版并传入 `--update-result` 报告路径；应用不替换自身 exe，不再发布或指向单文件原始 exe。

## 发布记录

v1.1.1 发布（2026-12-25）：`main` 推送并创建轻量标签 `v1.1.1`，GitHub Release <https://github.com/tiny-andr/anque-video-converter/releases/tag/v1.1.1> 为 Latest（非 draft、非 prerelease）。本次新增原生无界面 CLI（同一主程序支持探测、估算、`run`、`session` 与三语帮助），以及按模板映射的 `--accelerator auto|nvidia|amd|intel|cpu` 人类友好编码器选择和真实本机推荐。`cargo test --offline --locked` 全绿（库 204 通过 / 3 忽略、主程序 4、CLI 23、核心集成 69、文档契约 3、引擎契约 6，其余既有可选端到端项忽略）；`build.bat` 使用 `--features bundled` 完成发行构建与 Inno Setup 编译。Release 资产包含 `AnqueVideoConverter-Setup-1.1.1.exe`（67,317,480 字节，SHA-256 `f740e58d1be9dbb162eeba5fab0c622c1876c7e20805ed2692a23f9d705a623c`）、`anque_video_converter.exe`（119,981,056 字节，SHA-256 `b3304973a1fcd902364f3aca83fe8446818bc5c7cd7f030b8937380e3d6bd97f`）及三份许可说明。`update.json` 指向原始 exe，其大小与摘要须与 Release 资产和清单一致。发行原始 exe 实测 `--version` 输出 `1.1.1`、中文帮助包含 `--accelerator`，真实合成样片经 `--template hevc-mp4 --accelerator intel --quality low` 转码成功，成片探测 50 帧 / 25 fps / AAC。

v1.1.2 发布（2026-12-26）：`main` 推送并创建轻量标签 `v1.1.2`，GitHub Release <https://github.com/tiny-andr/anque-video-converter/releases/tag/v1.1.2> 为 Latest（非 draft、非 prerelease）。本次补齐出队前预检与失败说明，开始按钮与入队共用不可变任务快照并在编码器探测完成前自动等待；新增逐文件详情与多失败列表、失败项另起新任务重跑、自然排序导入与安全目录遍历、字幕草稿应用/移除与按当前帧设置剪辑边界，并为核心控件加入 UI Automation 无障碍支持；CLI 人类可读说明支持三语。`cargo test --offline --locked` 全绿（库 235 通过 / 3 忽略、主程序 4、CLI 24、核心集成 70、文档契约 3；其余测试二进制通过，既有可选端到端项保持忽略）；`build.bat` 使用 `--features bundled` 完成发行构建与 Inno Setup 编译。Release 资产包含 `AnqueVideoConverter-Setup-1.1.2.exe`（67,445,716 字节，SHA-256 `3ff2a1019c1ee540f9d9e28d076620d601b7d8a20625d937fe356efb49cdca48`）、`anque_video_converter.exe`（120,419,328 字节，SHA-256 `8a3513d490afef7bb4b0867083823b58ce96d96f3ed4e19f790ade48cb514da3`）及三份许可说明。`update.json` 指向原始 exe，其大小与摘要须与 Release 资产和清单一致；发行原始 exe 实测 `--version` 输出 `1.1.2`。

v1.1.2 安装包重制（2026-12-26）：修复干净 Windows 缺少 `VCRUNTIME140.dll`（MSVC C 运行库改为静态链接）、Hyper-V/远程桌面等无 OpenGL 2.0 环境启动闪退（系统 OpenGL 探测失败时加载随包 Mesa llvmpipe，本地补丁 `glutin`/`glutin_wgl_sys` 动态解析 WGL），安装器补齐运行中卸载强杀 `{app}` 进程、三语安装语言选择、默认勾选桌面快捷方式与立即启动、默认不勾的开机自启。`cargo test --offline --locked` 全绿（库 237、主程序 4、CLI 24、core 70、docs_contract 6 等）；虚拟机实测安装、打开界面、运行中卸载与自启项清理。Release 同名资产 `AnqueVideoConverter-Setup-1.1.2.exe` 替换为 82,790,669 字节、SHA-256 `adfd6067fe57f3565278d835cb8223636393b2223b00ee377bb2764f32afe46e` 的安装包；`update.json` 仍指向应用内自更新用的旧单文件 exe，不随安装包替换（当前自更新代码只支持替换 exe，不能直接下载安装器）。

v1.1.2 安装包规范命名重制（2026-12-27）：按 `packaging-installation-standards` 的全平台骨架与 Windows x64 规则（`<产品名称>-v<版本号>-win-x64.exe`），把安装包从旧名 `AnqueVideoConverter-Setup-1.1.2.exe` 统一改为 `AnqueVideoConverter-v1.1.2-win-x64.exe`，产品标识沿用既有的 `AnqueVideoConverter`，版本号仍为 1.1.2。Inno 的 `OutputBaseFilename`、`build.bat` 期望路径、`update.json` 的 `name`/`url`/`size`/`sha256` 与应用内清单校验同步，并移除 Inno 的 `0.0.0` 版本回退；应用内更新只以校验过的安装器为载体（`/SILENT /NORESTART /WAITPID=<PID> /RELAUNCH=1`，安装器等应用退出后覆盖并按 `/RELAUNCH=1` 传入一次性报告），不再替换自身 exe。主检出重新运行 `build.bat`（Rust release + Inno Setup 6.7.3 实际编译）得到 `dist\AnqueVideoConverter-v1.1.2-win-x64.exe`（82,789,621 字节，SHA-256 `edace2597a1ee510b1edfc147660ac1586b4ea1af2d15644d8bea728aaf1402d`），`dist\` 只含该安装包。`cargo test --offline --locked` 全绿（库 240 通过 / 3 忽略、主程序 4、CLI 24、核心集成 70、文档契约 8、引擎契约 7，其余可选端到端项保持忽略）；本次未安装、未运行安装包或卸载器，安装与静默自更新的运行时矩阵未验收。
