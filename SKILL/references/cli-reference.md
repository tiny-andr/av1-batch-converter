# Anque Video Converter CLI 参考手册（skill 参考层）

本文件是 `SKILL.md` 的按需参考：日常“转格式 / 放到某目录”照 `SKILL.md` 的模板一次 `run` 就结束，不需要读这里。遇到非日常功能、需要完整选项/REPL/错误码，或 `run` 没成功时才读对应章节。

同一个 `anque_video_converter.exe` 既是 GUI 也是原生无头 CLI（内嵌的 Rust 实现，不初始化窗口，不加载 libmpv，不需要 Python 或额外运行时）。真实成片只走正式引擎的校验、私有暂存、不覆盖的原子发布管线。仓库的深度手册是 `docs/CLI.md`：https://github.com/tiny-andr/anque-video-converter/blob/main/docs/CLI.md 。

## 目录

1. [程序位置、安装与构建](#1-程序位置安装与构建)
2. [通用约定](#2-通用约定)
3. [只读命令：formats / encoders / probe / subtitles / estimate](#3-只读命令formats--encoders--probe--subtitles--estimate)
4. [run：一条命令完成一个任务](#4-run一条命令完成一个任务)
5. [session：多任务与逐文件设置](#5-session多任务与逐文件设置)
6. [退出码、错误码与排障](#6-退出码错误码与排障)
7. [验证语义与可选核对](#7-验证语义与可选核对)

---

## 1. 程序位置、安装与构建

- **仓库：** https://github.com/tiny-andr/anque-video-converter
- **Releases：** https://github.com/tiny-andr/anque-video-converter/releases
- **程序文件名：** `anque_video_converter.exe`（Windows 10/11 x64）。安装后的主程序自带完整 CLI（旧版可能没有，见 1.2）；Release 只发布安装包 `AnqueVideoConverter-v<版本>-win-x64.exe`，不再单独发布裸 exe。

### 1.1 确定性查找顺序（`SKILL.md` 模板已实现）

| 顺序 | 位置 | 说明 |
|---|---|---|
| 1 | 环境变量 `ANQUE_CLI` | skill 模板的显式覆盖；设了就必须存在。 |
| 2 | `%LOCALAPPDATA%\Programs\Anque Video Converter\anque_video_converter.exe` | Inno 按用户安装的固定位置；存在就用它，不再找别的。 |
| 3 | 当前目录所在 git 仓库的 `target\release\anque_video_converter.exe` | 仅当 `git rev-parse --show-toplevel` 成功且该文件存在；用于在 anque 检出里开发时。 |
| 4 | 都没有 → 安装或构建（1.2） | 不要用其他候选凑合。 |

- **禁止**为找 exe 递归扫描：用 `Get-ChildItem -Recurse` 扫盘符根目录、`Program Files`、`AppData`、桌面、文档等既慢又不可靠。只按上表逐项 `Test-Path`。
- **有候选就直接 `run`**：不要预防性地跑 `--version`、`--help`、`formats`、`encoders`、`probe` 或列目录；它们只用于排障或任务真的需要媒体属性时。
- 仅当怀疑候选程序太旧（不认子命令）时才核对：`& $exe --version` 应输出 `anque_video_converter <版本>` 并退出 0；`& $exe --help --lang en` 第一行应含 `headless command line` 并立即退出 0。若拿到的是没有 CLI 的旧版：不要对它试 GUI、不要另写 Python/FFmpeg 外壳，改用 1.2 的新版安装包或源码构建。

### 1.2 下载安装或从源码构建（候选全都不存在时）

1. 从 Releases 下载正式版安装包 `AnqueVideoConverter-v<版本>-win-x64.exe` 并安装；装好后用 `%LOCALAPPDATA%\Programs\Anque Video Converter\anque_video_converter.exe`。仓库根目录 `update.json` 的 `downloads.windows-x86_64` 给出当前稳定版安装包的 `name`、直链 `url`、`size` 和 `sha256`，可作核对。
2. Releases 可能落后于源码。若发布版尚不认子命令，检出**包含本 skill 和 `src/cli/` 的源码分支或提交**，按 `DEVELOPMENT.md` 构建正式版（发行构建需要仓库规定的 FFmpeg 运行时）：

```powershell
git clone https://github.com/tiny-andr/anque-video-converter.git
cd anque-video-converter
# 先检出包含 CLI 的提交/分支
cargo build --release --locked
# 产物：target\release\anque_video_converter.exe
```

### 1.3 PowerShell 调用运算符 `&`（常见坑）

- 在 PowerShell 里把带引号的字面 exe 路径当命令时，前面必须有 `&`；否则第一段只是字符串表达式，后面的 `run` 被当成意外标记并报 `ParserError ... 意外的标记"run"`，程序根本没启动。

```powershell
& 'C:\My Tools\anque_video_converter.exe' run 'D:\clips\my movie.mp4' --out 'D:\out'
& $exe run 'D:\clips\my movie.mp4' --out 'D:\out'
```

- 不带引号的相对路径 `.\target\release\anque_video_converter.exe run ...` 不需要前导 `&`，但 `$exe` 变量和带空格的路径都要 `& $exe ...`。
- 不要照抄到 `cmd.exe`：`&` 是 PowerShell 运算符；cmd 中带引号的 exe 路径可直接调用。
- 无参数、只给媒体路径或未知裸词是 **GUI 兼容入口**。自动化和代理必须显式使用子命令、`--help` 或 `--version`。

---

## 2. 通用约定

1. **机器可读输出**：给 `run` 或 `session` 加 `--json`，stdout 只有逐行 JSON（NDJSON），人类日志/进度在 stderr。PowerShell 用 `1>` / `2>` 分流到不同文件，不要用会合并流的 `*>`；不要解析 stderr。中文路径环境下先 `[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)`，读文件用 `Get-Content -Encoding UTF8`。
2. **输出目录**：始终显式传绝对 `--out DIR`（或 session 的 `out`）。实际成片名由程序的不覆盖命名决定：读 `summary.outputs[].final_path`、`file_finished.final_path` 或 session 的完成事件，不要自己拼名字。同名冲突时程序自动换名（如强制随机后缀），绝不覆盖已有文件。
3. **任务模型**：一个 `run` 是一条任务。多个普通输入共用同一配方可以放同一次 `run`；`--trim`、`--subtitle`、`--burn-subtitle`、`--subtitle-style`、`--remove-embedded-subtitle` 等逐文件选项在 `run` 中只接受单输入。不同文件要不同剪辑/字幕、要可控队列或编辑已完成任务，用 `session`。
4. **引擎替你做的事**：不覆盖、不强制改输出名、不接受任意 FFmpeg 参数绕过 QC。HDR 源重编码时自动色调映射到 SDR（不是开关）；只换封装/复制视频流按定义保留原 HDR 信号。**编码后完整性全量解码校验默认关**：默认跳过编码后全量解码数帧/数样本的耗时检查，但保留编码前探测、FFmpeg 失败/非空检测、目标大小上限、成品首帧色彩检查、私有暂存与原子发布。严格校验只能在 GUI 设置里开启，写入的已保存偏好对所有入口生效；`run`/`session` 只读取它，没有命令行开关，代理不要改 GUI 配置。
5. **源文件只读**：不改名、不修改、不删除源；发布不覆盖已有文件。这些是引擎保证，日常不需要用哈希/修改时间来复核。
6. **编码器默认自动**：省略 `--accelerator` 和 `--backend`（或 `--accelerator auto`）＝程序真实试跑后硬件优先、再回退 CPU。绝大多数任务不要指定编码器。详见 4.3。
7. **不写 GUI 偏好**：CLI 只读取已保存的界面语言/输出目录/并发/编码后完整性校验偏好；`--out`、`--concurrency` 只影响本次运行。

### 2.1 从文件夹选输入（“前 N 集 / 全部”）

`SKILL.md` 模板里的规则：

```powershell
Get-ChildItem -LiteralPath $dir -File |
  Where-Object { $_.Extension -match '^\.(mp4|mov|mkv|avi|wmv|flv|webm|m4v|mts|m2ts)$' } |
  Sort-Object Name | Select-Object -First $N | ForEach-Object FullName
```

- 只取文件夹**顶层**；扩展名白名单与 GUI 导入列表一致，共 10 种：`.mp4 .mov .mkv .avi .wmv .flv .webm .m4v .mts .m2ts`（大小写不敏感）。`.xml`、`.nfo`、图片、`.srt` 等不计入，也不会传给 `run`；`.ts/.mpg/.3gp/.rmvb` 不在 GUI 白名单里，不应被文件夹扫描选中（用户点名某个具体文件时可直接把该文件路径放进 `$src` 交给引擎判断）。
- `Sort-Object Name` 按名称排序，“前 3 集/第 1 集/前 N 个”取前 N 个；`$firstN = $null` 取全部。需要别的顺序（如按修改时间）或排除某些文件时，直接把明确文件列表写进 `$src = @('...','...')`。
- 模板的 `$firstN` 对 `$src` 里的每个文件夹分别生效；需要“跨多个文件夹总共取前 N 个”时先自己列出明确的文件数组。
- **用户明确要求包含子文件夹**时才递归他指定的那个目录，并给 `Sort-Object` 一个确定顺序，例如：

```powershell
$inputs = @(Get-ChildItem -LiteralPath 'D:\clips\series' -Recurse -File |
  Where-Object { $_.Extension -match '^\.(mp4|mov|mkv|avi|wmv|flv|webm|m4v|mts|m2ts)$' } |
  Sort-Object FullName | ForEach-Object FullName)
```

  递归范围只限用户给的素材目录，绝不用于找程序。

### 2.2 目的地映射

- “下载目录 / 下载 / Downloads” → 当前用户的 `Join-Path $env:USERPROFILE 'Downloads'`。若该目录不存在（被重定向到别处），用注册表已知文件夹：

```powershell
[Environment]::ExpandEnvironmentVariables((Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders').'{374DE290-123F-4565-9164-39C4925E467B}')
```

- 桌面/文档同理可用 `[Environment]::GetFolderPath('Desktop')` / `'MyDocuments'`；用户给了具体路径就直接用，相对路径先转成绝对路径。

### 2.3 耗时与超时

- 编码耗时主要取决于素材时长、分辨率、编码器和硬件，不由 skill 或 agent 决定。硬件编码器可用时快得多；更长的剧集、电影成比例增加，CPU 软件编码（如 VP9、ProRes、无可用硬件时的 HEVC）会明显更慢。不要向用户承诺固定秒数。
- `run` 是前台同步命令。代理工具通常应在前台等它结束；若工具默认超时偏短，在**同一个调用**里把超时调大（如 600000 ms），不要先起后台再轮询。
- 整部电影级的长任务预计超过工具前台上限时：用工具的后台执行能力跑**同一条** `run ... --json 1> $log 2> $err`，日志放 `$env:TEMP` 或项目 `tmp/`；之后读 `$log` 最后一行是否已是 `summary`（或 stderr 末尾）判断结果。不要为了探状态再启动第二个实例控制第一个；V1 没有跨进程 daemon。
- 不要用“先跑一次看多久”或重复编码来加速/验证；一次运行就是交付。

---

## 3. 只读命令：formats / encoders / probe / subtitles / estimate

| 命令 | 用途 |
|---|---|
| `--help [--lang zh-CN\|ja\|en]`、`help <topic>`、`<cmd> -h` | 顶层/命令帮助；不建窗、退出 0 |
| `--version`、`-V` | 打印版本，退出 0 |
| `formats [--json]` | 列出 10 个内置模板和合法键 |
| `encoders [--codec h264\|hevc\|av1\|vp9\|prores] [--json]` | 用真实 FFmpeg 试跑各编码后端的可用性 |
| `probe <文件>... [--json]` | 只读媒体/色彩/HDR 策略探测 |
| `subtitles list <文件> [--json]` | 列出内嵌字幕流 |
| `subtitles extract <文件> --stream N [--out DIR] [--json]` | 导出内嵌文本字幕，绝不覆盖已有字幕 |
| `estimate <输入> [估算选项] [--json]` | 真跑短样片估算整片大小；是估算，不是保证 |
| `run [选项] <输入>...` | 前台完成一个转码任务，适合脚本、批处理同配方 |
| `session [--json] [--lang ...]` | 有状态 REPL：草稿、逐文件修饰、多任务队列、暂停/继续/停止 |

`gui [路径]` 可显式启动 GUI；`--test-mode` 只属于 debug + `test-hooks` 测试构建，正式 release 明确拒绝。以下命令是**按需**使用：日常转换前后都不需要拿它们做例行检查。

### 3.1 `formats` / `encoders`

```powershell
& $exe formats --json
& $exe encoders --codec h264 --json
& $exe encoders --codec prores --json
```

- `formats --json` 的合法值来自程序自身表，不靠文档手抄。任务类型 `output_content` 包含 `full_video/audio_only/video_only/separate`；质量 `high/medium/low`；分辨率 `source/2160p/1080p/720p`；音频 `m4a/mp3/flac/wav/opus`；还有 `accelerator` 数组列出合法加速器值。
- ProRes profile 的键是 `proxy|lt|422|422_hq|4444|4444_xq`，默认 `422_hq`；不要写成 `standard/hq/4444xq`。
- 模板 id：`h264-mp4 h264-mkv hevc-mp4 hevc-mkv av1-mp4 av1-mkv av1-webm vp9-webm vp9-mkv prores-mov`；默认 `h264-mp4`。
- `encoders` 会真实启动 FFmpeg 试跑（试跑全部后端通常也要数秒）；可用性因机器和驱动而异。人类可读输出对每种编码给出本机推荐及可直接照抄的 `--accelerator` 值（如 `--accelerator intel`），再列每个后端的 `[available]`/`[unavailable]` 与高级键；`--json` 返回 `{ffmpeg, backends:[{codec,key,label,hardware,available}]}`。推荐≠保证所有素材都适合，实际运行仍校验。
- `run`/`session` 未指定编码器或指定 `auto` 时会在冻结任务前按硬件优先顺序真实探测；显式 `--accelerator` 同样先试跑所选映射结果，失败报错不降级。因此日常根本不需要先手动跑 `encoders`。

### 3.2 `probe`

```powershell
& $exe probe "D:\clips\a.mp4" --json
```

stdout 是数组，每个输入一项。主要字段：`path`、`duration_sec`、`fps`、`width`、`height`、`total_frames`、`rotation_deg`、`audio_streams`、`audio_codec`、`audio_sample_rate`、`color`、`reencode_color_policy`。

- `reencode_color_policy`：`pass_through`（普通 SDR 或保持原信号）、`tone_map_to_sdr`（重编码会自动转 SDR）、`unsupported`（如无法安全处理的杜比视界情形）。
- 只读，不改源文件。用于：用户问时长/分辨率/帧率/音轨/是否 HDR；估算剪辑帧区间是否越界；诊断色彩策略。**不用于**例行确认成片。
- `probe` **没有** `video_codec` 字段；不要用它核对输出编码器，也不要为了看编码器去调用外部 `ffprobe`。
- `probe` 的 `total_frames` 是程序侧的帧数估计；编码输出的容器级帧数（外部 ffprobe 的 `nb_frames`）可能比它少 1–2 帧，这是 B 帧/容器延迟统计差异，不代表丢帧，更不影响成片。不要因此跑 `ffprobe -count_frames` 全量解码。

### 3.3 `subtitles`

```powershell
& $exe subtitles list "D:\clips\ep.mkv" --json
& $exe subtitles extract "D:\clips\ep.mkv" --stream 0 --out "D:\subs" --json
```

- `--stream N` 是 `subtitles list` 返回的 **0 基 ordinal**，不是容器绝对流索引。
- 文本字幕（如 subrip/ass/mov_text 等）可导出为 srt/ass；位图字幕（PGS/VobSub 等）明确拒绝。
- 省略 `--out` 导出到当前目录；同名字幕自动换不冲突的名字，不覆盖。
- 只读源文件；独立子命令不启动转码。

### 3.4 `estimate`

只估算**普通全视频有损重编码**的整片大小。真实编码一段短样片后外推，不能保证成片精确大小。

```powershell
& $exe estimate "D:\clips\a.mp4" --quality low --json
& $exe estimate "D:\clips\a.mp4" --template hevc-mp4 --resolution 1080p --accelerator cpu --json
& $exe estimate "D:\clips\a.mp4" --template hevc-mp4 --backend hevc_cpu --json   # 高级精确键，同样可用
```

- 接受：一个输入、`--template`（非 ProRes 有损模板）、`--quality`、`--resolution`、`--accelerator auto|nvidia|amd|intel|cpu`、`--json`、`--quiet`；显式 `--kind convert` 等同默认。高级 `--backend KEY|auto` 仍可用，但不能和 `--accelerator` 同时给（`conflicting_options`）。
- 估算的 `backend` 字段是真实选中的规范键。显式 `--accelerator intel` 会先试跑该编码器，不可用报 `backend_unavailable`（退出 3）；`cpu` 对 AV1 选首个真正能跑的软件编码器。自动模式优先可用硬件；`--accelerator` 不会悄悄回退。
- **拒绝**而非忽略：其他 `--kind`、`--target-size`、`--prores-profile`、`--trim`、`--audio-format`、`--loudness`、字幕/烧录/移除、`--out/--name/--custom-name/--concurrency/--dry-run/--lang`；这些返回退出 2、`code:"inapplicable_option"`。
- JSON 字段：`estimated_bytes`、`estimated_mib`、`sample_bytes`、`sample_secs`、`output_secs`、`template`、`backend`、`estimate_not_guarantee:true`。临时样片自动清理，不发布成片。

---

## 4. run：一条命令完成一个任务

### 4.1 基本形式

```powershell
& $exe run "D:\clips\a.mp4" --out "D:\out" --json 1> run.ndjson 2> run.err
```

- 默认：`--kind convert`、`h264-mp4`、`medium`、分辨率跟随源、原文件名、不响度、不指定目标大小、自动后端。
- `--out DIR`：相对路径按当前目录绝对化；省略时用已保存输出偏好或程序默认目录。脚本/代理始终传绝对路径。
- 也可用 `run [选项] -- <路径...>` 把 `-` 开头的文件当输入。
- `--dry-run`：解析、真实试跑后端、冻结并打印计划，不启动编码、不产出成片。引擎规范化输出目录时可能创建所选目录本身。
- `SKILL.md` 的模板就是 `& $exe run @inputs --template $template --out $outDir @extra --json`；`$extra` 里放下面表格中适用的选项。

### 4.2 `--kind` 语义

| kind | 行为 | 关键限制 |
|---|---|---|
| `convert`（默认） | 完整视频转码；模板决定容器/编码 | 质量档、分辨率、响度、目标大小、字幕等按适用性校验 |
| `remux` | 只换封装，不重编码 | 不接受 `--accelerator`/`--backend`、质量、分辨率、目标大小、剪辑；可用 `--remove-embedded-subtitle N`。模板仍决定输出容器（默认 `h264-mp4` → mp4；要 mkv 就用 `hevc-mkv`/`h264-mkv` 等 mkv 模板，视频/音频流照样复制） |
| `audio-only` | 只提取编码音频 | 不接受 `--accelerator`/`--backend`、质量、分辨率、目标大小、自定义主名、软/烧录字幕；音频格式 `m4a/mp3/flac/wav/opus`（默认 `mp3`） |
| `video-only` | 只输出画面，不输出音轨 | 可有损重编码、质量、分辨率、目标大小；不接受 `--loudness`、软字幕 |
| `separate` | 成片视频 + 独立音轨 sidecar | 默认直接复制视频流，快，不做帧精确剪辑；要剪辑或重编码画面必须加 `--reencode-video`；可 `--audio-format`，默认 `mp3` |
| `merge` | 输入顺序即成片顺序，合并为一个整片 | 至少 2 个输入；只产出一个主成片；支持 `--target-size`；不能带软字幕。`run` 的逐文件字幕/剪辑只接受单输入，因此多输入 merge 不能同时用 `run --subtitle/--burn-subtitle/--trim`，需用无字幕源或预处理素材 |

`--kind` 与 `--template` 相互独立：前者决定任务形式，后者决定输出配方。不要用不存在的 kind 名代替模板。

### 4.3 选编码器：优先省略或用 `--accelerator`；`--backend` 只留给需要精确键的脚本

**默认最省事也最稳：两个都不写（或 `--accelerator auto`）。** 程序真实试跑后按硬件优先顺序选可用编码器，再回退 CPU；普通用户或不确定硬件时不要手填内部键。

| `--accelerator`（人类/常用） | 含义 | 程序按 `--template` 映射到的规范后端 |
|---|---|---|
| `auto`（或省略，推荐） | 真实试跑，硬件优先，再 CPU | 冻结任务时自动决定 |
| `nvidia` | NVIDIA NVENC | H.264 `h264_nvidia`；HEVC `hevc_nvidia`；AV1 `nvidia`（裸键）；VP9/ProRes 不支持，退出 2 |
| `amd` | AMD AMF | `h264_amd` / `hevc_amd` / `amd`（AV1）；VP9/ProRes 不支持，退出 2 |
| `intel` | Intel QSV | `h264_intel` / `hevc_intel` / `intel`（AV1）；VP9/ProRes 不支持，退出 2 |
| `cpu` | CPU 软件编码 | `h264_cpu` / `hevc_cpu` / AV1 真试跑取首个可用 `cpu`（libsvtav1）或 `cpu_aom`（libaom）/ `vp9_cpu` / `prores_cpu` |

- 人类不用记 `hevc_intel` 等后缀：例如 `--template hevc-mp4 --accelerator nvidia` 自动等价于 `--backend hevc_nvidia`。名称大小写不敏感，`auto|nvidia|amd|intel|cpu` 之外报 `unknown_accelerator`（退出 2）。
- `--accelerator` 与 `--backend` 互斥（`conflicting_options`）。只在实际编码视频时适用；remux/audio-only/默认 copy 视频流的 separate 会以 `inapplicable_option` 拒绝，separate 重编码要加 `--reencode-video`。
- 显式指定意味着“就要它”：本机不可用/不支持就报错（`backend_unavailable` 或 `accelerator_not_available`），绝不悄悄换成 CPU 或别家。`estimate` 先真实试跑所选编码器；没有任何可用编码器才是 `no_encoder`。自动模式才允许硬件不可用时回退 CPU。
- `encoders` 人类输出直接写 `Recommended for <codec> on this PC: ... To request it: --accelerator <值>`；`--json` 返回原始后端键和真实可用性，形状不变。
- 不要为了“提速”手选编码器：自动模式本来就会按硬件优先顺序真实试跑并选最快的可用后端，默认留空即可。只有用户明确要求某类编码器或排障时才写 `--accelerator`。

**高级接口：编码后端键 `--backend` 必须匹配 `--template` 的编码族。** `--backend` 保留给脚本/需要精确键的高级用法，不是普通用户界面，也不是跨编码器通用的厂商名；同一家厂商在不同目标编码下键名不同。先确定 `--template`，再选该表里的键。

| 目标模板（示例） | 显式 `--backend` 合法键（按自动优先级） | 说明 |
|---|---|---|
| H.265/HEVC：`hevc-mp4`、`hevc-mkv` | `hevc_nvidia`、`hevc_amd`、`hevc_intel`、`hevc_cpu` | NVENC → AMF → QSV → libx265 CPU |
| H.264/AVC：`h264-mp4`、`h264-mkv` | `h264_nvidia`、`h264_amd`、`h264_intel`、`h264_cpu` | NVENC → AMF → QSV → libx264 CPU |
| AV1：`av1-mp4`、`av1-mkv`、`av1-webm` | `nvidia`、`amd`、`intel`、`cpu`、`cpu_aom` | 历史键没有 `av1_` 前缀：NVENC → AMF → QSV → libsvtav1 → libaom CPU |
| VP9：`vp9-webm`、`vp9-mkv` | `vp9_cpu` | 仅 CPU libvpx-vp9，没有硬件加速后端 |
| Apple ProRes：`prores-mov` | `prores_cpu` | 仅 CPU prores_ks，用 `--prores-profile` 而非 `--quality` |

- 所有键和实际可用性以 `encoders --json` 为准；`formats --json` 给出模板。显式可用后端优先于自动顺序，例如 HEVC 用 `--backend hevc_cpu`、H.264 用 `--backend h264_intel`、AV1 用 `--backend nvidia`。
- 键不能跨编码族：HEVC 模板写 `--backend h264_nvidia` 或 AV1 模板写 `--backend hevc_nvidia` 是用法错误（`backend_codec_mismatch`）。HEVC/H.264 不能写裸 `nvidia`；裸 `nvidia/amd/intel` 只属于 AV1。CPU 键同样按族区分（`hevc_cpu`、`h264_cpu`、AV1 的 `cpu|cpu_aom`、`vp9_cpu`、`prores_cpu`）。
- 只指定 `--backend KEY`、不指定模板时默认模板是 `h264-mp4`；要指定其他编码族的加速器必须同时设置对应模板。显式不可用会明确报错，不会降级到别的后端。

### 4.4 全部配方选项

| 选项 | 说明 |
|---|---|
| `--template ID` | 内置模板，默认 `h264-mp4`；合法 id 见 3.1 或 `formats --json` |
| `--quality high\|medium\|low` | 有损视频质量档，默认 `medium`；ProRes 用 `--prores-profile`，不接受 quality |
| `--resolution source\|2160p\|1080p\|720p` | 只缩小不放大，默认 `source`；仅实际编码视频时适用 |
| `--prores-profile proxy\|lt\|422\|422_hq\|4444\|4444_xq` | 仅 ProRes 模板且实际编码视频；默认 `422_hq` |
| `--accelerator auto\|nvidia\|amd\|intel\|cpu` | **首选的人类友好选项**。省略/auto = 启动前真实探测硬件优先；`nvidia/amd/intel/cpu` 按 `--template` 映射到该族正确后端，显式不可用或模板不支持就报错，不降级。仅实际编码视频时适用 |
| `--backend KEY\|auto` | **高级/代理精确键**，一般不用；必须匹配模板编码族（见 4.3）。不能和 `--accelerator` 同用；不编码视频/只复制视频的 kind 拒绝 |
| `--target-size MiB` | 1..=1000000 的整数；支持 convert、video-only、merge 的有损重编码（ProRes 除外）；其他 kind 报错。CPU 目标大小走两遍 |
| `--audio-format m4a\|mp3\|flac\|wav\|opus` | 独立音轨编码，仅 audio-only/separate；默认 `mp3` |
| `--loudness` | 开启 −14 LUFS 响度标准化，默认关；仅 convert/audio-only/separate 且编码音频时 |
| `--copy-video-stream` / `--reencode-video` | 仅 separate，二者互斥；默认 copy。某些组合（如复制流 + 剪辑）会明确拒绝 |
| `--out DIR` | 输出目录 |
| `--name original\|random_suffix\|custom` | 默认 `original`；同目录同名冲突时原命名策略可强制随机后缀，绝不覆盖 |
| `--custom-name NAME` | 仅 `--name custom`；主名会清洗，空/全非法字符拒绝；audio-only 不接受 custom |
| `--concurrency 1..16` | 本任务并发数，不写 GUI 偏好 |
| `--trim START..END` | 帧号闭区间、末帧包含（`0..24` 是 25 帧）；真实探测源 fps/总帧并验证越界；仅单输入；remux 与复制视频快拒绝 |
| `--subtitle PATH`（可重复） | 软封装外部字幕，仅单输入；容器兼容性由引擎校验 |
| `--burn-subtitle PATH` + `--subtitle-style auto\|unified` | 烧录恰好一个外部字幕到画面；需要实际重编码视频；仅单输入；style 仅与 burn 同用；`auto` 保留 ASS 样式，`unified` 用统一样式（Clear） |
| `--remove-embedded-subtitle N`（可重复） | 仅 remux；N 为 0 基内嵌字幕 ordinal |
| `--json` | stdout 仅 NDJSON；人类进度不混入 |
| `--quiet` | 人类模式不打印普通进度/日志，失败仍可见 |
| `--dry-run` | 冻结并输出计划，不启动编码 |
| `--lang zh-CN\|ja\|en` | 引擎日志/事件文本语言；也接受 `zh/ja/en` |
| `--` | 其后全部是输入路径 |

软字幕与烧录互斥。显式给出不适用或互相冲突的选项是用法错误（退出 2），通常在任何输出目录创建或 FFmpeg 编码之前拒绝；不要通过删掉选项指望程序“自动忽略”。`run` 中显式指定的编码器不可用或没有可用后端是环境类错误（`backend_unavailable`/`no_encoder`，退出 3）；VP9/ProRes 根本没有该硬件则退出 2 `accelerator_not_available`；具体 `code` 见输出。自动模式才允许硬件不可用时回退 CPU。

### 4.5 示例

```powershell
# 默认小白路径：H.264 MP4 + AAC
& $exe run "D:\clips\a.mp4" --out "D:\out"

# 前 25 帧、响度标准化、指定安全主名
& $exe run "D:\clips\a.mp4" --out "D:\out" --trim 0..24 --loudness `
  --name custom --custom-name "成片 01" --json

# 多个完整文件共用一套配方
& $exe run "D:\clips\ep01.mp4" "D:\clips\ep02.mp4" --template hevc-mp4 --out "D:\out"

# 只提取音轨
& $exe run "D:\clips\a.mp4" --kind audio-only --audio-format flac --out "D:\out"

# 只换封装并移除第 0 条内嵌字幕
& $exe run "D:\clips\a.mkv" --kind remux --remove-embedded-subtitle 0 --out "D:\out"

# 分离：默认复制视频流；要帧精确剪辑或重编码画面则显式 reencode
& $exe run "D:\clips\a.mp4" --kind separate --audio-format m4a --out "D:\out"
& $exe run "D:\clips\a.mp4" --kind separate --reencode-video --accelerator cpu --trim 0..24 --out "D:\out"

# 有序合并，目标 50 MiB，自动后端
& $exe run "D:\clips\part1.mp4" "D:\clips\part2.mp4" --kind merge --target-size 50 --out "D:\out"

# 烧录字幕
& $exe run "D:\clips\a.mkv" --burn-subtitle "D:\clips\a.srt" --subtitle-style unified --out "D:\out"

# 自定义成片主名（仅在用户明确要求时）
& $exe run "D:\clips\a.mp4" --out "D:\out" --name custom --custom-name "成片 01"
```

### 4.6 `run --json` 输出

- stdout 每行一个 JSON。正常转码事件包括 `run_started`、`task_started`、`batch_started`、`file_started`、`file_progress`、`file_finalizing`、`color_adapted`、`file_finished`、`batch_finished`、`task_finished`、`run_finished`、`log` 等；不同 kind 不必全部出现。
- `file_progress` 含文件 id、`pct`、可能还有 `eta`；`file_finished.outcome` 为 `done/failed/canceled`，失败带 `error.human` 和建议。
- **最后一条固定 `type:"summary"`**。字段：`ok`、`exit_code`、`task_id`、`done`、`failed`、`total`、`stopped`、`outputs`。每个输出有 `input/status/final_path/sidecar_path`（成功时）或失败 `detail/error`；未完成是 `not_finished`。`separate` 的主成片在 `final_path`、独立音轨在 `sidecar_path`。merge 的 total 是一个交付物，不是片段数。
- 参数错误（退出 2）和部分环境错误在 `--json` 下 stdout 只有一行 `{"type":"error","code":...,"message":...,"suggestion":...,"exit_code":2|3}`，没有 summary；顶层命令分类阶段的部分用法错误可能仍是 stderr 短句。退出非 0 时同时读 stdout 最后一行和 stderr。
- `summary.ok == true` 等价于 `exit_code == 0` 且每个 output 都是 `done`。退出码 1 时 `outputs` 里已完成项仍是 `done` 并带 `final_path`，可如实报告。

PowerShell 消费方式（与 `SKILL.md` 模板相同）：

```powershell
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$log = Join-Path $env:TEMP 'anque-run.ndjson'; $err = Join-Path $env:TEMP 'anque-run.err'
& $exe run "D:\clips\a.mp4" --out "D:\out" --json 1> $log 2> $err
$code = $LASTEXITCODE
$summary = Get-Content -LiteralPath $log -Encoding UTF8 -Tail 1 | ConvertFrom-Json
if ($code -eq 0 -and $summary.ok) { $summary.outputs | ForEach-Object { $_.final_path } }
```

人类模式：进度/日志写 stderr，最终汇总写 stdout。不要靠 stdout 出现“完成”中文判断结果，用退出码与 JSON 状态。

### 4.7 运行中控制

`run` 启动后可在 stdin 逐行发送：

| 控制行 | 作用 |
|---|---|
| `pause` | 冻结本进程当前这批活动 FFmpeg 子进程，并阻止启动新子进程 |
| `resume` | 原地恢复同一批冻结进程，不是重启任务 |
| `stop` | 终止子进程（含冻结的）、丢弃未完成暂存；已发布成片保留 |
| `status` | JSON 模式额外输出 `{"type":"status","run":...,"tasks":...}`；人类模式打印状态 |

- `Ctrl+C` 等同请求停止，主循环交给引擎清理后再退出。
- stdin 到 EOF **不等于停止**：重定向自 `NUL` 或已关闭的脚本会继续到完成。
- 暂停只是会话内冻结活子进程：不释放 CPU 但**不保证释放内存**、不是磁盘检查点、不跨重启、不保证所有硬件编码器解冻表现。退出后未完成部分作废；已发布成片保留。
- 没有跨终端 `pause` 命令或后台常驻服务。

---

## 5. session：多任务与逐文件设置

`session [--json] [--lang zh-CN|ja|en]` 是同一个 exe 内的有状态 REPL。适合多文件各自 trim/字幕、多任务排队、查看/编辑已完成任务、暂停/继续。状态只在当前进程；退出即丢，不持久化到磁盘，不能跨进程查看或操控。

- 管道和交互终端都可；`--json` 时每行是 `result`、`error` 或事件对象。
- 每行一条命令；路径有空格用单/双引号包住。**反斜杠是字面量**，Windows 路径原样写，不需要双写。行首 `#` 是注释。未闭合引号报用法错。
- JSON 模式下命令解析/执行出错通常打印 `error` 对象且会话继续（之后可继续命令）；运行中拒绝普通 `quit` 的提示可能写在 stderr。最终进程退出码沿用最后一次运行（0/1/4）。

### 5.1 推荐脚本流程：先 `enqueue` 再 `start`

```powershell
$script = @'
template h264-mp4
accelerator cpu
quality low
name original
out D:\work\anque-out
add "D:\clips\a.mp4" "D:\clips\b.mp4"
trim 1 0..24
enqueue
start
wait
tasks
quit
'@
$script | & $exe session --json --lang zh-CN 1> "$env:TEMP\anque-session.ndjson" 2> "$env:TEMP\anque-session.err"
$code = $LASTEXITCODE
```

- 管道喂脚本时每条命令一行；`out` 用绝对目录；`add` 打印草稿 file id，后续 `trim/subtitles/burn/...` 用这个 id，不是任务 id。
- `enqueue` 冻结当前草稿为任务并打印 task id；之后改草稿不影响已封存任务。JSON 中 `start` 活动时返回的 `lifecycle` 是 `lifecycle_running`；`status` 的 `run.lifecycle` 用同一枚举（如 `lifecycle_paused`、`lifecycle_stopped`）。
- `wait` **阻塞到当前这一轮真正结束**，期间照常输出事件；排在其后的 `tasks/status/quit` 不会提前执行。没有活动运行时立即返回。
- `tasks` 的完成结果留在原槽位：`state:"completed"`、`completion:{done,failed}`。停止后再 `start` 只续跑未完成输入，最终计数累计整个任务的输入。
- 重跑已完成/失败任务：`edit <task-id>` 修改工作副本 → `save`（重新 queued）→ `start`。`cancel` 放弃编辑并恢复原草稿。没有 `requeue-failed` 命令，它会提示走 `edit/save/start`。
- 交互/管道里做一次性转换用 `run` 更简单；需要逐文件不同设置或队列控制才用 `session`。

### 5.2 草稿配方命令

| 命令 | 取值/说明 |
|---|---|
| `template <id>` | 内置模板 id；先选模板再选编码器 |
| `accelerator <auto\|nvidia\|amd\|intel\|cpu>` | 人类友好选择；按当前模板映射并立即真实试跑，成功才固定规范后端键，失败保留原选择并返回错误。`auto` 清除固定选择、恢复自动；省略/auto 推荐 |
| `backend <key\|auto>` | 高级/代理精确键，按 4.3 表匹配当前模板；同样真实试跑（不可用报错且不改原选择）。`auto` 清除固定选择、恢复自动 |
| `quality <high\|medium\|low>` | 有损视频质量档 |
| `resolution <source\|2160p\|1080p\|720p>` | 输出分辨率上限 |
| `prores <profile>` | ProRes profile 键 |
| `kind <convert\|remux\|audio-only\|video-only\|separate\|merge>` | 切换草稿任务类型，也接受下划线别名 |
| `audio-format <m4a\|mp3\|flac\|wav\|opus>` | 独立音轨格式 |
| `loudness <on\|off>` | 响度标准化 |
| `copy-video <on\|off>` | separate 视频流复制开关；off 等同重编码 |
| `target-size <MiB\|off>` | 目标大小或关闭 |
| `name <original\|random_suffix\|custom [主名]>` | custom 主名可含空格，如 `name custom 我的 成片 01` |
| `out <dir>` | 成片输出目录；自动转绝对路径 |
| `concurrency <1..16>` | 并发 |
| `show` | 查看当前草稿/状态 |

- 交互中也可用 `kind remux` 等，但 `run --kind` 的适用性规则同样适用于最终引擎；不适用组合会报错而不是静默忽略。
- `accelerator` 按当前模板立即映射并固定规范键（`template hevc-mp4` → `accelerator intel` 后为 `hevc_intel`）。切换模板到**另一编码族**时引擎会清除固定后端、回到自动：之后转 H.264 要重新 `accelerator intel` 才会固定 `h264_intel`，不会悄悄把 HEVC 的键带过去；同族换封装（如 `hevc-mp4` → `hevc-mkv`）保留。`--json` 中：`accelerator`/`backend <key>` 成功结果为规范键，`accelerator auto` 返回 `auto`，`template` 结果与 `settings.backend` 在未固定或跨族重置后为 `null`。

### 5.3 草稿文件与逐文件修饰

| 命令 | 说明 |
|---|---|
| `add <path>...` | 添加一个或多个视频；自动发现同名外挂字幕规则同 GUI；打印分配的文件 id |
| `remove <id>...` | 从草稿移除文件 |
| `clear-draft` | 清空草稿 |
| `probe <id\|path>` | 探测草稿源，只读 |
| `trim <id> START..END` | 对该文件设帧精确闭区间；真实探测 fps/总帧并拒绝越界 |
| `untrim <id>` | 取消该文件剪辑 |
| `subtitles <id> <path>...` | 设置该文件的外挂软字幕列表 |
| `burn <id> <on\|off>` | 开/关该文件烧录；on 需恰好一个已选字幕 |
| `subtitle-style <id> <auto\|unified>` | 烧录样式 |
| `remove-subtitles <id> N...` | 移除指定内嵌字幕 ordinal |
| `subs list <id>` | 列出该文件内嵌文本/位图字幕流 |
| `subs extract <id> --stream N [--out DIR]` | 导出该文件字幕。`--out` 只影响本次导出，**不改草稿的成片 out**；省略时用当前草稿输出目录 |

### 5.4 封存任务队列

| 命令 | 说明 |
|---|---|
| `enqueue` | 冻结当前草稿为一个任务（新任务默认勾选），并清空草稿 |
| `tasks` | JSON 返回 `{tasks:[...]}`；每项含 id/kind/checked/state/completion/params/inputs |
| `task show <id>`、`task remove <id>` | 查看/删除单个任务 |
| `check all`、`check none`、`check <id> on\|off` | 勾选参与下一次 start 的未完成任务 |
| `move <id> <position>` | 调整任务顺序（0 基位置） |
| `tasks-clear` | 清空任务队列 |
| `edit <id>`、`save`、`cancel` | 快照工作副本编辑；保存后重置为 queued，取消恢复之前草稿 |

已完成任务不参与下一次 `start`。编辑已完成/中断任务会把整个任务重新排队；保存后要再 `start`。

### 5.5 运行控制与退出

| 命令 | 说明 |
|---|---|
| `start [task-id...]` | 开始当前勾选任务；带 id 只选这些任务。`start` 即返回，事件在后续输出。没有 `enqueue` 而直接 `start` 也可运行当前草稿的普通批次，但不会形成可查询的封存任务；代理优先用 `enqueue` 再 `start` |
| `pause` / `resume` / `stop` | 同 `run` 的引擎语义；停止可终止冻结子进程 |
| `status`、`watch` | JSON 输出当前 `run`（lifecycle/files/tasks 计数等）与 `tasks`；`watch` 是同一查询入口，不是另起监控服务 |
| `wait` | 阻塞等当前运行结束；结果 `result` 含 `waiting/finished/exit_code` |
| `tasks` / `task show` | 运行中可查看进度/结果；运行中的运行状态以 `status` 或 `file_progress` 为准 |
| `log`、`log clear`、`clear-log` | JSON 模式下日志本就作为事件流输出；这些是提示/清理入口 |
| `redetect` | 重新真实试跑编码器可用性 |
| `help` 或 `?` | REPL 内帮助 |
| `quit` / `exit [--force]` | 空闲时退出；运行中普通 `quit` 被拒绝并继续会话；`wait` 后再 `quit`，或 `quit --force` 请求停止清理并在当前运行结束后退出 |

- `session` 的 `Ctrl+C`（或 Windows Break）运行中请求 `stop`，由引擎取消、清理本进程 FFmpeg、保留已发布成片，退出码 4；空闲时结束会话并沿用上次运行退出码。
- stdin EOF 时若仍有活动运行，会话会等活动结束再退出；不会中断编码。
- 要跑两组不同配方：可以在同一会话 `enqueue` 多个不同任务再 `start`；也可分两次调用 exe。

### 5.6 `session --json` 对象形状

- 命令成功：`{"type":"result","command":"tasks","ok":true,"result":{...}}`。`command` 对 `task show` 等是首词，`subs extract` 是 `subs`；解析时同时看返回内容，必要时用 `--json` 事件流定位。
- 命令失败：`{"type":"error","command":"...","code":"...","message":"...","suggestion":...,"exit_code":...}`；一般 REPL 不中断。
- 引擎事件直接以 `type` 区分，包括 `task_enqueued`、`task_started`、`file_started`、`file_progress`、`color_adapted`、`file_finalizing`、`file_finished`、`task_finished`、`task_failed`、`task_interrupted`、`batch_finished`、`run_started`、`run_finished`、`log`；队列操作还有 `tasks_selection_changed`、`task_reordered`、`tasks_removed`、`task_edit_started`、`task_snapshot_updated`、`task_edit_cancelled`。字幕导出结果以 `subs extract` 的 `result` 为准。
- `file_progress` 是节流后的进度；`file_finished.outcome` 为 `done/failed/canceled`。完成看 `run_finished`、`tasks[].state == "completed"` 和真实产物存在，不只看日志。
- 实际行为以 `& $exe session --json` 与 `docs/CLI.md` 为准；脚本不要依赖日志文本语言。

### 5.7 暂停、停止、续跑的最小流程

1. `start` 后等 `file_finished` 第一条 `done`（或等进度到合适位置）再写 `stop`。注意要持续持有子进程 stdin 才能发送控制行；不要关 stdin 后期待用它控制。
2. 等 `run_finished` 且 `stopped:true`；此时 `wait` 结果退出码 4。已发布文件保留，未完成暂存丢弃。
3. 若还要继续，向**同一个活进程**写 `start`，它只跑剩余未完成输入；完成后 `tasks[].completion.done` 是累计值。
4. `pause` 只冻结同一批进程；恢复用 `resume`，终止用 `stop`。这不是断点，进程退出后不能从磁盘恢复冻结编码。

---

## 6. 退出码、错误码与排障

### 6.1 退出码

| 退出码 | 含义 | 代理动作 |
|---|---|---|
| `0` | 成功；应交付成片已发布（或只读/帮助成功） | `summary.ok` 为 true 且 outputs 都是 `done` 时直接交付 `final_path` |
| `1` | 已进入执行，但有输入编码/校验/发布失败，或任务预检失败记入结果 | 读失败 `error.human`/`suggestion`，已成功 outputs 保留；修素材/兼容性/配方后再试 |
| `2` | 用法/配方错误：未知命令/选项、缺值、互斥或显式不适用选项、坏范围/枚举、estimate 不支持项 | 修命令行，不要原样重试；读 `code`/`suggestion` |
| `3` | 环境/前置不满足：FFmpeg 不可用、无可用后端、源不存在、输出目录不可用、估算不可用等 | 检查源路径/权限/`encoders`/运行时 |
| `4` | 被停止/Ctrl+C，或仍有输入未完成 | 报告部分完成，列已发布成片；同一活 session 可续跑 |

常见错误 `code`（不是穷尽列表）：`unknown_option`、`unknown_kind`、`missing_input`、`merge_needs_two`、`inapplicable_option`、`conflicting_options`、`missing_value`、`unknown_template`、`unknown_quality`、`unknown_resolution`、`unknown_audio_format`、`unknown_name_mode`、`unknown_subtitle_style`、`bad_target_size`、`bad_concurrency`、`bad_trim`、`bad_subtitle_ordinal`、`trim_out_of_range`、`missing_custom_name`、`per_file_options_need_single_input`、`copy_video_stream` 组合相关、`trim_in_remux`、`trim_in_video_copy`、`unknown_accelerator`、`accelerator_not_available`、`backend_codec_mismatch`、`backend_unavailable`、`no_encoder`、`ffmpeg_unavailable`、`source_missing`、`bad_output_dir`、`clip_meta_unavailable`、`subtitle_extract_failed`。会话还有状态类错误（如运行中锁定任务、编辑状态不符、`not_running` 等）。

- 失败不发布未通过校验的文件；不要把“进程退出 0”当成唯一验证，检查最终成片路径和探测结果。
- 返回 `unsupported`/`tone_map_to_sdr` 等色彩策略时按程序结果说明，不声称已保留 HDR；只换封装/复制不可悄悄改成重编码，需要重编码就用支持的 kind/模板。
- `--test-mode` 在正式 release 拒绝是安全边界，不是待修 bug。

### 6.2 排障速查

| 现象 | 原因与处理 |
|---|---|
| 找不到 exe / 模板抛 `Anque Video Converter not found` | 按第 1 节顺序核对三个候选；都没有才安装或构建。不要递归扫描磁盘。 |
| `run` 报未知子命令，或弹出 GUI 窗口 | 拿到的是没有 CLI 的旧版。换新版安装包或按 1.2 从含 `src/cli/` 的源码构建；不要改走 GUI 自动化。 |
| 工具输出里中文/符号乱码 | PowerShell 默认控制台编码不是 UTF-8。先 `[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)`；读 NDJSON 用 `-Encoding UTF8`。 |
| `ConvertFrom-Json` 报错或解析不到 summary | 确认只读 stdout 重定向的 `$log`，不要读 stderr 或合并流；取 `-Tail 1`。退出非 0 时最后一行可能是 `type:"error"`；若进程被超时杀掉则可能没有 summary，看 stderr 末尾/日志进度。 |
| 工具前台等待超时 | 在同一次调用里调大超时重试；预计超过上限的整部电影用后台执行同一条命令写日志，再读最后一行 summary。不要另起实例控制它。被强杀不会留下半成品成片（未完成暂存在私有位置丢弃）。 |
| 成片名和源名一样，或源名带 `-AVC` 但内容是 HEVC | 正常。程序按源文件名发布，不改名、不按编码标签重写；`final_path` 原样报告，禁止 `Rename-Item`/`Move-Item`。只有用户明确要自定义名才用 `--name custom --custom-name ...`。 |
| 输出目录已有同名文件 | 程序自动换名（如追加随机后缀），不覆盖；直接报告实际 `final_path`。不要删除已有文件来“腾位置”。 |
| 外部 ffprobe 的 `nb_frames` 比 `probe` 的 `total_frames` 少 1–2 | 统计口径差异（B 帧/容器延迟），解码帧数与源一致，不是丢帧。不要 `-count_frames` 全量解码，不重编码。 |
| 显式 `--accelerator intel`（或 nvidia/amd）失败 | 本机没有该可用硬件或模板不支持（VP9/ProRes）。去掉显式编码器用默认自动，或按提示改用 `--accelerator cpu`；不要写 `--backend` 绕过。 |
| 显式 `--backend` 报 `backend_codec_mismatch` | 键与模板编码族不匹配（见 4.3 表）；改用 `--accelerator` 或模板对应的键，并去掉 `--accelerator`。 |
| 用户要“小一点/指定大小” | 明确目标体积用 `--target-size MiB`（如 50）；只说想小一点可先 `estimate` 看各档大小，或明确要低画质才 `--quality low`。默认 medium 已兼顾。 |
| 输入是 10 种扩展名之外的文件（如 `.ts`） | 文件夹扫描只认 GUI 白名单；用户点名的具体文件可直接放入 `$src` 让引擎探测/尝试，失败按错误信息处理。 |
| 用户要按秒剪辑，但 `--trim` 只吃帧号 | 先用 `probe 源 --json` 取 `fps`、`total_frames`，换算帧号（闭区间、末帧包含）；或直接向用户确认起止时间。不要外部 ffmpeg 剪。 |

### 6.3 常见 PowerShell 坑

- 字面引号路径前必须 `&`（1.3）；`--out` 后带空格的路径加引号；路径含 `[ ]` 时用 `-LiteralPath`。
- 不要把 `foreach (...) { ... } | Format-Table` 直接连写（`foreach` 语句不能直接接管道，会报空管道元素）；用 `$rows = @(foreach (...) { ... }); $rows | ...` 或 `ForEach-Object`。
- `ConvertFrom-Json` 会把 ISO 时间字符串自动转成 `[datetime]`，和字符串直接 `-eq` 比较会得到 `False`；需要比较时统一 `[string]`/`[datetime]` 类型。日常转换不需要比较时间。
- 原生命令退出码只在命令结束后读 `$LASTEXITCODE`；不要用 `$?` 判断 exe 的业务结果。

---

## 7. 验证语义与可选核对

- **引擎已经做的**：编码前真实探测（时长、帧率、色彩/HDR 策略）、HDR→SDR 自动映射、后端真实试跑（自动模式回退 CPU）、FFmpeg 非零退出/失败检测、输出非空、目标大小硬上限、成品首帧色彩检查、私有暂存与不覆盖的原子发布。源文件永远只读。`run` 退出 0、`summary.ok:true`、outputs 全 `done` 就代表成片已经校验并发布。
- **默认不做的**：编码后全量解码数帧/数音频样本的完整性校验默认关闭（在 GUI 设置开启后才生效，写入已保存偏好；CLI 只读，没有开关）。所以成片能正常播放且发布成功，不等于做过全量逐帧解码——这是设计上的速度取舍。
- **日常成功后不要额外核对**：不再 `probe` 成片、不调用外部 `ffprobe`/`ffmpeg`、不 `-count_frames`、不 `Get-FileHash`/SHA-256、不比修改时间、不重跑。这些只消耗时间，不改变交付结果；在大素材上全量解码的耗时可能接近甚至超过编码本身。
- **只有用户明确要求“检查/验证成片”时才做**，并如实说明做了什么、没做什么：
  - 轻量只读：`& $exe probe <成片> --json` 看时长、分辨率、帧率、音轨、色彩策略；或按用户要求用外部 ffprobe 看容器/编码名。`probe` 不报告编码名。
  - 哈希/逐帧解码属于重量级核对，仅在用户明确要求时执行并先说明耗时；不要把它们变成默认流程，也不要据此改名或重编码成片。
- 自己产生的临时日志/测试产物放 `$env:TEMP` 或项目 `tmp/`，可清理自己创建的那部分；用户成片和已有文件一律不动。
