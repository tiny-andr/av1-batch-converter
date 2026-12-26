# AGENTS.md — Anque Video Converter 协作指南

给在本仓库工作的编码代理看。只写代码、测试和现有文档表达不了的规则；功能范围先读 [PRODUCT.md](PRODUCT.md)，视觉看 [DESIGN.md](DESIGN.md)，构建与发行红线看 [DEVELOPMENT.md](DEVELOPMENT.md)。实际行为以 `src/`、`tests/`、`build.bat`、`update.json` 为准。

## 1. 项目速览

Windows 10/11 x64 原生桌面应用：Rust + egui/eframe（glow），纯 Rust 界面，视频处理交给自带 FFmpeg 子进程。核心模型是 **草稿 → 封存为任务 → 队列执行**：入队即冻结参数快照，完成结果留在原槽位。原文件永远只读，成片先写私有暂存，完整校验后才以不覆盖的原子方式发布。

目标是批量挂机的普通用户：添加文件、选内置输出配方、开始，然后不用读日志也能知道每个任务在做什么、结果如何。不要把它做成工具箱或专业调参面板。

## 2. 功能设计铁律：用户是小白

任何新功能、选项、提示、报错、默认值都先过这一节；它与性能、代码简洁或“参数更灵活”冲突时优先。

1. **默认用户不懂专业参数**：HDR/SDR、码率、采样率、容器、编码器、像素格式、色彩空间、帧率、响度、关键帧等术语和配置，不能成为用对功能的前提。用户只表达结果诉求：画面别偏色、手机能放、文件小一点、声音别忽大忽小。
2. **能自动做对的默认自动做对**：系统能可靠判断的专业逻辑必须内置为自动行为，不要把正确行为做成默认关闭、等用户自己发现再打开的开关。“默认关，出了问题用户自己找选项”按设计缺陷处理。例：检测到 HDR 源且要重编码成普通 SDR 输出，必须自动做色调映射，不设默认关闭的「HDR→SDR」开关。
3. **专业选项只做高级覆盖项**：绝大多数功能不暴露专业配置；确需可调时先给安全推荐默认，用结果和人话描述选项及后果，专业名称放次级说明或高级设置，不阻塞主流程。
4. **自动不等于静默乱来**：自动处理要留普通人看得懂的被动反馈（任务行徽标、完成摘要、日志），让用户知道系统替他做了什么；做不到、组合冲突或有损时用结果语言说明原因，不静默降级、不拿错误结果冒充成功。
5. **只在真正主观且无法可靠推断时才让用户选**：能给推荐就给推荐，不用技术问题考用户。偏好型功能若默认关，也必须让不懂术语的用户能发现、能理解何时需要。
6. **验收从小白路径走**：不懂任何术语的用户、不改任何默认设置、直接点开始，必须得到正确结果；需要先打开某个专业选项才能正确的判不通过。计划、设计评审、实机验收都按此检查。

文案三语（简体中文 / 日本語 / English）同等完整，落在 `src/i18n.rs`；状态必须有文字或图形，颜色只是辅助。

## 3. 产品与工程红线

- **原片不可侵犯**：不修改、不改名、不删除源文件；成片绝不覆盖已有文件。不要为了让测试变绿放宽安全断言。
- **不做剪辑器**：功能只挂在转换流程上；区间功能界面叫「剪辑」，内部可叫 trim，单区间、帧精确、末帧包含、重编码。仅换封装/复制视频流与裁剪互斥，必须显式拦截。
- **诚实降级**：编码器/滤镜/组合能力靠真实试跑或真实 FFmpeg 测试决定，不猜显卡或版本；不支持就明确禁用或报错并说明原因，不静默改参数、不发布未通过校验的文件。
- **保持轻量单 exe**：Rust + egui + 自带 FFmpeg 子进程；不引入重型运行时。libmpv 只给剪辑预览用，进剪辑窗才按需加载、关闭即销毁；普通启动和批量转换不加载。新增依赖、二进制体积、常驻内存要提前说明。
- **内存敏感**：用户关注内存占用。方案阶段主动指出可能增大内存的设计（整片进内存、大缓冲/浮点帧、并发倍数、GPU 上下文驻留等），并给规避办法；完成后实测峰值，不拿逻辑推演冒充实测。
- **安静联网**：唯一联网是更新检查，静态 HTTPS 清单、用户确认后下载并校验 SHA-256；不加账号、遥测、上传、GitHub API 调用。
- **只发安装包，不发单文件版**：Release 只发布 Windows 安装包 `AnqueVideoConverter-v<版本>-win-x64.exe`（固定规则 `<产品名称>-v<版本号>-<平台>-<架构>.exe`，版本号不带 `v`，Windows x64 标签固定 `win-x64`）；不发布、不生成单文件独立版 exe，不把 `target\release\anque_video_converter.exe` 当交付物或 Release 附件。`installer\anque-video-converter.iss` 的 `OutputBaseFilename`、`build.bat` 的期望路径、`update.json` 的 `downloads.windows-x86_64.name`/`url` 与 `src\update.rs` 的校验必须同名同版本。
- **暂停语义如实**：暂停是会话内冻结 FFmpeg 子进程，释放 CPU 不保证释放内存，不是磁盘检查点；不要宣传成跨重启续转。
- **隐私**：用户的真实媒体路径（NAS/私人目录等）不得写进受版本控制的文件、测试夹具、注释或提交信息；只能写进被忽略的 `tmp/` 下的工作记录。真实影片只做只读探测；验收用合成小样本或短小样片，别把几十 GB 正片入队等待转换。

## 4. 构建、测试与交付

| 目的 | 命令 / 说明 |
|---|---|
| 默认验证 | `cargo test --offline --locked`，必须全绿 |
| 测试接口默认套件 | `cargo test --offline --locked --features test-hooks`（debug，不碰 `target/release`）；需要带接口的可执行文件给 `tools/test-hooks-smoke.ps1` 时用 `cargo build --offline --locked --features bundled,test-hooks`，产物在 `target/debug/anque_video_converter.exe`。`build.rs` 直接拒绝 release + `test-hooks`，不要再想办法把测试接口编进 `target/release` |
| 真实媒体 E2E | `#[ignore]` 用例会启动真实 FFmpeg，按需跑相关文件，例如 `cargo test --offline --locked --test p1_e2e -- --ignored --test-threads=1`；不要用默认套件全绿冒充实跑过 E2E |
| 常规发行构建 | `cargo build --release --offline --locked`，更新 `target/release/anque_video_converter.exe`；用户实测的是这个 release 二进制，只跑 debug 或只跑测试不算交付 |
| 完整打包 | `build.bat`：校验/获取固定版本运行时 → `--features bundled` 构建 → Inno Setup 6 生成安装包（`dist/` 只含安装包，不生成任何其他文件）；会清空重建 `dist/`，只在需要打包或发版时跑 |

- 改动代码或影响运行行为的资源后，跑相关测试并完成规范 release 构建；构建日志/临时产物放 `tmp/`，收尾清理自己的临时文件。
- `cargo test --offline --locked --test docs_contract` 锁定文档契约：`DESIGN.md` frontmatter 色板必须等于 `src/theme.rs` 调色板，`update.json` 版本必须等于 `Cargo.toml`，文档内相对链接必须有效。改主题、版本、文档时一起对齐。
- 发布流程、资产命名和更新清单规则见 [DEVELOPMENT.md](DEVELOPMENT.md)，不要自行改已发布清单语义。

## 5. 代码地图（`src/`）

| 模块 | 职责 |
|---|---|
| `main.rs`、`app*.rs` | 入口与 egui 界面：主窗/右栏/队列/剪辑字幕浮窗/合并/设置/更新；`app.rs` 最大，改 UI 先定位对应子模块。显式 CLI 子命令/帮助/版本在 `main.rs` 最前面分流，不初始化 eframe/winit |
| `engine/` | 正式编译的无头编排（由原 `test-hooks` 会话提升）：`SessionOptions` 配置只读/读写与输出策略、真实后端试跑、任务队列与 worker 事件泵；`test_hooks/` 只是 debug HTTP 薄适配 |
| `cli.rs`、`cli/` | 主 exe 原生 CLI：解析/帮助/退出码、配方映射、只读探测、`run` 前台执行、`session` REPL；转码仍只经 `TaskQueue → prepare_batch → worker` |
| `task_model.rs`、`task_exec.rs`、`batch_plan.rs` | 草稿、任务快照/状态、入队规范化、准备批处理；任务类型与参数归属看这里 |
| `formats.rs` | 编码器/后端/封装/质量档位与 FFmpeg 视频、音频参数构造；改编码参数先核对这里及 `tests/formats_core.rs` |
| `p0.rs`、`subtitles.rs`、`subtitle_style.rs`、`merge.rs`、`target_size.rs`、`estimate.rs` | 输出内容策略、帧精确裁剪、字幕、合并归一化、目标大小与试编码预估、取样预估 |
| `worker.rs`、`ffmpeg.rs` | 批处理 worker、真实编码/混流/校验/发布；FFmpeg 命令构造、探测、帧数/音频样本数/色彩 QC。改管线必须配真实媒体测试 |
| `preview.rs` | libmpv 懒加载预览与 GL 渲染；遵守按需加载/销毁生命周期 |
| `naming.rs`、`progress.rs`、`presets.rs`、`settings.rs`、`i18n.rs`、`theme.rs` | 永不覆盖的命名、进度解析、预设、持久化偏好、三语、主题色板 |
| `explorer.rs`、`shell_integration.rs`、`notifications.rs`、`platform.rs`、`icons.rs`、`update.rs`、`cli.rs` | Windows 资源管理器集成、通知/提示音、平台细节、图标、更新、命令行 |
| `test_hooks/` | 仅 `--features test-hooks` 编译的无头测试接口，不进入正式发行版行为 |

`tests/`：默认单测/集成测试 + 以 `_e2e`、`pause_resume`、`test_hooks` 为代表的真实媒体 ignored 用例。改校验、滤镜、编码参数时先写能失败的测试，再用真实 FFmpeg 样本验证；不要只验能解码或容器时长。

依赖与生成的运行库：`vendor/ffmpeg/`、`vendor/libmpv/`、`vendor/mesa/`、`target/`、`dist/`、`build/`、`tmp/` 均被忽略，不进 git；FFmpeg/libmpv/Mesa 由固定版本、SHA-256 校验的脚本获取。

## 6. 工作区与 Git

- scratch、探针、截图、测试媒体、一次性脚本、中间日志一律放项目内 `tmp/`（已忽略）；成品不放 `tmp/`，完成后删除自己的 MB 级临时产物，仓库根目录不新增临时文件。
- **未经用户本轮明确同意，不执行 `git add` / `git commit` / `git commit --amend` / `git merge` / `git reset` / `git push`**。改完验证通过就停，改动留在工作区并告诉用户改了哪些文件；是否提交由用户决定。
- 不要改动或清理不是本次任务产生的并行改动、暂存内容或其他分支/worktree；破坏性操作先列清单并确认。

## 7. 规则与强制手段

规则必须配一个让它不能悄悄复发的东西；没有自动手段的只留给需要判断的选择。改代码时发现规则没有被强制，先补强制再谈文档。

| 规则 | 强制手段（本地与 CI 跑同一条命令） |
|---|---|
| 长期偏好只按单个键落盘；草稿、任务快照、侧栏工作副本和测试夹具绝不写进用户配置 | `settings::Preference` 是唯一写入口：每个变体只对应一个校验过的键，草稿配方没有变体；GUI 只有 `ConverterApp::new()` 绑定真实设置路径，`from_saved()` 为 `None`。由 `settings::preference_tests::*`、`app::preference_persistence_tests::*` 锁定 |
| 编码器预设/码控语义按家族声明一次；目标大小参数、两遍判断、UI 摘要都从后端自己的档位表派生，不许按后端 key 手抄第二份 | `formats::EncoderFamily` + `Backend.family`（穷尽 `match`）；QSV 预设只用语义常量 `QSV_PRESET_VERYSLOW`；`tests/formats_core.rs::every_qsv_path_uses_the_quality_biased_preset_and_summarizes_what_it_sends`、`target_size::tests::target_video_args_replace_quality_tiers_for_every_lossy_backend` 的固定参数继承断言 |
| `target/release/anque_video_converter.exe` 只能来自不带 `test-hooks` 的 release 构建 | `build.rs` 对 release + `test-hooks` 直接报错并给出 debug 命令；CI 同跑负向构建检查 |
| 文档里的三语键、占位符、调色板、版本与相对链接和代码一致 | `tests/core.rs::strings_have_unique_keys_and_every_language`、`format_placeholders_match_across_languages`；`tests/docs_contract.rs`（色板=`theme.rs`、`update.json`=`Cargo.toml`、相对链接可解析） |
| libx265 CPU 的质量档与目标大小路径都必须带 `bframes=0`；能力与降级靠真实试跑，不猜 | `tests/formats_core.rs::libx265_cpu_tiers_disable_b_frames_for_lossless_segmentation`、`target_size::tests::*`；真实 FFmpeg E2E 是 `#[ignore]`，改到对应管线时按第 4 节按需实跑，不能拿默认套件冒充实测 |
| 安装包固定命名 `AnqueVideoConverter-v<版本>-win-x64.exe`，Inno、构建脚本、更新清单与应用内校验四处一致；更新只经已校验安装器静默交接，应用不替换自身 exe | `tests/docs_contract.rs::installer_artifact_name_is_shared_by_inno_build_manifest_and_updater`、`installer_accepts_the_silent_self_upgrade_switches_the_updater_sends`；`src/update.rs` 的清单命名与安装器交接单测 |
| 成片绝不覆盖已有文件，原片只读 | `tests/core.rs::existing_file_in_the_output_folder_is_not_replaced`、`existing_file_is_never_reused`、`work_name_never_collides_with_final`；真实发布走 `naming.rs` + `worker.rs` 的原子不覆盖路径 |
| 每次改完编译规范 release 二进制并实测 | 第 4 节 release 命令；这是交付动作，没有测试能替操作者确认 `target/release` 已被更新。带 `test-hooks` 的构建不再能污染它 |
| 未经本轮明确同意不执行 `git add/commit/amend/merge/reset/push`；真实媒体路径、私有目录不进入受版本控制文件 | 需要判断与授权，无仓库内自动强制；评审和提交者自行把关 |

新增或修改一条规则时：能架构消灭就删掉这条；只能测试就写会真失败的测试；只剩判断题才写进本表或上文。

新增或改变任何转码用户功能时，同时评估 GUI 与无头引擎/CLI 两条入口；纯参数/命名/校验规则继续只放在 formats/p0/task_model/task_exec/worker，CLI 不复制第二份业务语义。CLI 只读已保存偏好，不写 GUI 配置；release 仍不得带 test-hooks。
