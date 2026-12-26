---
name: anque-video-converter-cli
description: 使用 Anque Video Converter 原生无头 CLI 完成 Windows 视频探测、体积估算、转码、剪辑、字幕、合并与队列控制。需要操作 anque_video_converter.exe、选择正确命令或解析 JSON 输出、退出码时使用。
---

# Anque Video Converter 原生 CLI

用同一个 `anque_video_converter.exe` 无窗口完成转码相关任务。它是内嵌在程序里的原生 Rust CLI，不是外部 Python harness；不初始化 GUI，也不加载 libmpv。真实成片只走正式引擎的校验、暂存和不覆盖发布管线。

## 1. 先拿到带 CLI 的程序

- **仓库：** https://github.com/tiny-andr/anque-video-converter
- **Releases：** https://github.com/tiny-andr/anque-video-converter/releases
- **程序文件名：** `anque_video_converter.exe`（Windows 10/11 x64）
- **项目内稳定手动入口：** `docs/CLI.md`；本 skill 是给编码代理的操作速查，规则以仓库代码与手册为准。

获取顺序：

1. 先看当前工作区/项目内是否已有 `target/release/anque_video_converter.exe`（或项目自带的正式发行程序），它通常就是最新可用二进制。
2. 需要下载时，从上面的仓库进入 Releases，下载正式版安装包 `AnqueVideoConverter-v<版本>-win-x64.exe` 并安装；Release 不再单独发布 `anque_video_converter.exe`，它是安装后的主程序名。仓库根目录的 `update.json` 的 `downloads.windows-x86_64` 给出当前稳定版安装包的 `name`、直链 `url`、`size` 和 `sha256`，可用作核对；装好后用安装目录里的 `anque_video_converter.exe` 执行下面的 CLI 命令。
3. Releases 可能落后于源码。若下载的程序不认识子命令或 `--help` 没有立即返回无头帮助，说明拿到的是没有 CLI 的旧版；不要对它试 GUI、不要另写 Python/FFmpeg 外壳。检出**包含本 skill 和 `src/cli/` 的源码分支或提交**，按 `DEVELOPMENT.md` 构建正式版：

```powershell
git clone https://github.com/tiny-andr/anque-video-converter.git
cd anque-video-converter
# 先检出包含 CLI 的提交/分支；发行构建需要仓库规定的 FFmpeg 运行时
cargo build --release --locked
# 产物：target\release\anque_video_converter.exe
```

确认拿到的是带 CLI 的版本：

```powershell
$exe = ".\target\release\anque_video_converter.exe"
& $exe --version                         # 输出 anque_video_converter <版本>，退出 0
& $exe --help --lang en                  # 第一行含 headless command line，退出 0
```

> **PowerShell 调用运算符 `&`（实测踩坑）：** 在 PowerShell 里直接用引号包住的字面 exe 路径当命令时，前面必须加 `&`；否则第一段只是字符串表达式，后面的 `run` 会被当成意外标记并报 `ParserError ... 意外的标记“run”`，程序根本没启动。正确写法：
>
> ```powershell
> & 'H:\path\to\anque_video_converter.exe' run 'D:\clips\my movie.mp4' --out 'D:\out'
> ```
>
> 本文示例统一写成 `& $exe ...`（第一行给 `$exe` 赋路径，`&` 已写好）。也可以直接用不带引号的相对路径 `.\target\release\anque_video_converter.exe run ...`，这时不需要前导 `&`；但换成带空格的引号路径 `'C:\My Tools\anque_video_converter.exe'` 就又要加 `&`。不要照抄到 `cmd.exe`：`&` 是 PowerShell 调用运算符，cmd 中带引号的 exe 路径可直接调用，而 `&` 在 cmd 是命令分隔符。

> 无参数、只给媒体路径或未知裸词是 **GUI 兼容入口**。自动化和代理必须显式使用下面列出的子命令、`--help` 或 `--version`。

## 2. 推荐工作方式

1. 不确定模板或参数时先 `formats --json`。编码器一般不用指定，省略让程序自动挑；人类要指定就用 `--accelerator cpu|nvidia|amd|intel`，不要手拼内部键。不确定机器实际可用硬件时跑 `encoders`（人类看推荐）或 `encoders --json`（代理读真实可用性），不要猜 NVENC/QSV/AMF 可用。
2. 要程序化处理，给 `run` 或 `session` 加 `--json`，**逐行解析 stdout 的 NDJSON**，不要把 stderr 或人类日志混进去解析。PowerShell 抓纯 stdout 用 `1>` / `2>` 分流，不要用会合并流的 `*>`。
3. 始终显式传 `--out` 或先 `out` 设置绝对目录。实际成片名由不覆盖命名决定，从 `summary.outputs[].final_path`、`file_finished.final_path` 或 session 的完成事件读取，不要自己拼名字。
4. 一个 `run` 是一条任务。多个普通输入共用同一配方可以放同一次 `run`；`--trim`、字幕、`--custom-name` 等逐文件选项在 `run` 中只接受单输入。不同文件要不同剪辑/字幕、或要可控队列，用 `session`。
5. 不覆盖、不强制改输出名、不直接调用任意 FFmpeg 参数绕过 QC。程序对 HDR 重编码自动色调映射；只换封装/复制视频流保留原 HDR 信号。**编码后完整性校验默认关：** 编码完成后全量解码视频数帧、解码音频数样本的耗时检查默认跳过，只保留编码前探测、FFmpeg 失败/非空检测、目标大小上限、成品首帧色彩检查、私有暂存与原子发布。需要严格全解码核对时，由用户在 GUI 设置开启；它写入的已保存偏好对所有入口生效。`run`/`session` 只读取它，没有命令行开关，代理不要改 GUI 配置。
6. 编码可能很久。代理应使用工具的后台进程/超时机制保存并读取 NDJSON 输出；不要为了探状态启动第二个实例控制第一个实例，V1 没有跨进程 daemon。

## 3. 命令总览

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

全局兼容约束：`gui [路径]` 可显式启动 GUI；`--test-mode` 只属于 debug + `test-hooks` 测试构建，正式 release 明确拒绝。CLI 只读取已保存的界面语言/目录/并发偏好，不改写 GUI 配置。

### 选编码器：优先省略或用 `--accelerator`；`--backend` 是高级/代理精确键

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
- 显式指定意味着“就要它”：本机不可用/不支持就报错（`backend_unavailable` 或 `accelerator_not_available`），绝不悄悄换成 CPU 或别家。`estimate` 先真实试跑所选编码器；没有任何可用编码器才是 `no_encoder`。
- `encoders` 人类输出直接写 `Recommended for <codec> on this PC: ... To request it: --accelerator <值>`；`--json` 返回原始后端键和真实可用性，形状不变。`formats --json` 多一个 `accelerator` 数组列出合法值。

### 高级接口：编码后端键 `--backend` 必须匹配 `--template` 的编码族

`--backend` 保留给脚本/需要精确键的高级用法，不是普通用户界面。它不是跨编码器通用的厂商名；同一家厂商在不同目标编码下键名不同。先确定 `--template`，再选该表里的键。

| 目标模板（示例） | 显式 `--backend` 合法键（按自动优先级） | 说明 |
|---|---|---|
| H.265/HEVC：`hevc-mp4`、`hevc-mkv` | `hevc_nvidia`、`hevc_amd`、`hevc_intel`、`hevc_cpu` | NVENC → AMF → QSV → libx265 CPU |
| H.264/AVC：`h264-mp4`、`h264-mkv` | `h264_nvidia`、`h264_amd`、`h264_intel`、`h264_cpu` | NVENC → AMF → QSV → libx264 CPU |
| AV1：`av1-mp4`、`av1-mkv`、`av1-webm` | `nvidia`、`amd`、`intel`、`cpu`、`cpu_aom` | 历史键没有 `av1_` 前缀：NVENC → AMF → QSV → libsvtav1 → libaom CPU |
| VP9：`vp9-webm`、`vp9-mkv` | `vp9_cpu` | 仅 CPU libvpx-vp9，没有硬件加速后端 |
| Apple ProRes：`prores-mov` | `prores_cpu` | 仅 CPU prores_ks，用 `--prores-profile` 而非 `--quality` |

- 所有键和实际可用性以 `encoders --json` 为准；`formats --json` 给出模板。显式可用后端优先于自动顺序，例如 HEVC 用 `--backend hevc_cpu`、H.264 用 `--backend h264_intel`、AV1 用 `--backend nvidia`。
- 键不能跨编码族：HEVC 模板写 `--backend h264_nvidia` 或 AV1 模板写 `--backend hevc_nvidia` 是用法错误。HEVC/H.264 不能写裸 `nvidia`；裸 `nvidia/amd/intel` 只属于 AV1。CPU 键同样按族区分（`hevc_cpu`、`h264_cpu`、AV1 的 `cpu|cpu_aom`、`vp9_cpu`、`prores_cpu`）。
- 只指定 `--backend KEY`、不指定模板时默认模板是 `h264-mp4`；要指定其他编码族的加速器必须同时设置对应模板。显式不可用会明确报错，不会降级到别的后端。

## 4. 只读探测与估算

### `formats` / `encoders`

```powershell
& $exe formats --json
& $exe encoders --codec h264 --json
& $exe encoders --codec prores --json
```

- `formats --json` 的合法值来自程序自身表，不靠文档手抄。任务类型 `output_content` 包含 `full_video/audio_only/video_only/separate`；质量 `high/medium/low`；分辨率 `source/2160p/1080p/720p`；音频 `m4a/mp3/flac/wav/opus`。
- ProRes profile 的键是 `proxy|lt|422|422_hq|4444|4444_xq`，默认 `422_hq`；不要写成 `standard/hq/4444xq`。
- 模板 id：`h264-mp4 h264-mkv hevc-mp4 hevc-mkv av1-mp4 av1-mkv av1-webm vp9-webm vp9-mkv prores-mov`；默认 `h264-mp4`。
- `encoders` 会真实启动 FFmpeg 试跑；可用性因机器和驱动而异。人类可读输出对每种编码给出本机推荐及可直接照抄的 `--accelerator` 值（如 `--accelerator intel`），再列每个后端的 `[available]`/`[unavailable]` 与高级键；`--json` 仍只返回 `{ffmpeg, backends:[{codec,key,label,hardware,available}]}`。推荐≠保证所有素材都适合，实际运行仍校验。
- `run`/`session` 未指定编码器或指定 `auto` 时会在冻结任务前按硬件优先顺序真实探测；显式 `--accelerator` 同样先试跑所选映射结果，失败报错不降级。

### `probe`

```powershell
& $exe probe "D:\clips\a.mp4" --json
```

stdout 是数组，每个输入一项。主要字段：`path`、`duration_sec`、`fps`、`width`、`height`、`total_frames`、`rotation_deg`、`audio_streams`、`audio_codec`、`audio_sample_rate`、`color`、`reencode_color_policy`。

- `reencode_color_policy`：`pass_through`（普通 SDR 或保持原信号）、`tone_map_to_sdr`（重编码会自动转 SDR）、`unsupported`（如无法安全处理的杜比视界情形）。
- 只读，不改源文件。它是合成或未知素材的预检入口。

### `subtitles`

```powershell
& $exe subtitles list "D:\clips\ep.mkv" --json
& $exe subtitles extract "D:\clips\ep.mkv" --stream 0 --out "D:\subs" --json
```

- `--stream N` 是 `subtitles list` 返回的 **0 基 ordinal**，不是容器绝对流索引。
- 文本字幕（如 subrip/ass/mov_text 等）可导出为 srt/ass；位图字幕（PGS/VobSub 等）明确拒绝。
- 省略 `--out` 导出到当前目录；同名字幕自动换不冲突的名字，不覆盖。
- 只读源文件；独立子命令不启动转码。

### `estimate`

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

## 5. `run`：一条命令完成一个任务

### 基本形式

```powershell
& $exe run "D:\clips\a.mp4" --out "D:\out" --json 1> run.ndjson
```

- 默认：`--kind convert`、`h264-mp4`、`medium`、分辨率跟随源、原文件名、不响度、不指定目标大小、自动后端。
- `--out DIR`：相对路径按当前目录绝对化；省略时用已保存输出偏好或程序默认目录。代理优先绝对路径。
- 也可用 `run [选项] -- <路径...>` 把 `-` 开头的文件当输入。
- `--dry-run`：解析、真实试跑后端、冻结并打印计划，不启动编码、不产出成片。引擎规范化输出目录时可能创建所选目录本身。

### `--kind` 语义

| kind | 行为 | 关键限制 |
|---|---|---|
| `convert`（默认） | 完整视频转码；模板决定容器/编码 | 质量档、分辨率、响度、目标大小、字幕等按适用性校验 |
| `remux` | 只换封装，不重编码 | 不接受 `--accelerator`/`--backend`、质量、目标大小、剪辑；可用 `--remove-embedded-subtitle N` |
| `audio-only` | 只提取编码音频 | 不接受 `--accelerator`/`--backend`、质量、分辨率、目标大小、自定义主名、软/烧录字幕；音频格式 `m4a/mp3/flac/wav/opus` |
| `video-only` | 只输出画面，不输出音轨 | 可有损重编码、质量、分辨率、目标大小；不接受 `--loudness`、软字幕 |
| `separate` | 成片视频 + 独立音轨 sidecar | 默认直接复制视频流，快，不做帧精确剪辑；要剪辑必须加 `--reencode-video`；可 `--audio-format`，默认 `mp3` |
| `merge` | 输入顺序即成片顺序，合并为一个整片 | 至少 2 个输入；只产出一个主成片；支持 `--target-size`；不能带软字幕。`run` 的逐文件字幕/剪辑只接受单输入，因此多输入 merge 不能同时用 `run --subtitle/--burn-subtitle/--trim`，需用无字幕源或预处理素材 |

`--kind` 与 `--template` 相互独立：前者决定任务形式，后者决定输出配方。不要用不存在的 kind 名代替模板。

### 全部配方选项

| 选项 | 说明 |
|---|---|
| `--template ID` | 内置模板，默认 `h264-mp4`；合法 id 见 `formats --json` |
| `--quality high\|medium\|low` | 有损视频质量档，默认 `medium`；ProRes 用 `--prores-profile`，不接受 quality |
| `--resolution source\|2160p\|1080p\|720p` | 只缩小不放大，默认 `source`；仅实际编码视频时适用 |
| `--prores-profile proxy\|lt\|422\|422_hq\|4444\|4444_xq` | 仅 ProRes 模板且实际编码视频；默认 `422_hq` |
| `--accelerator auto\|nvidia\|amd\|intel\|cpu` | **首选的人类友好选项**。省略/auto = 启动前真实探测硬件优先；`nvidia/amd/intel/cpu` 按 `--template` 映射到该族正确后端，显式不可用或模板不支持就报错，不降级。仅实际编码视频时适用 |
| `--backend KEY\|auto` | **高级/代理精确键**，一般不用；必须匹配模板编码族（见上）。不能和 `--accelerator` 同用；不编码视频/只复制视频的 kind 拒绝 |
| `--target-size MiB` | 1..=1000000 的整数；支持 convert、video-only、merge 的有损重编码（ProRes 除外）；其他 kind 报错 |
| `--audio-format m4a\|mp3\|flac\|wav\|opus` | 独立音轨编码，仅 audio-only/separate；默认 `mp3` |
| `--loudness` | 开启 −14 LUFS 响度标准化，默认关；仅 convert/audio-only/separate 且编码音频时 |
| `--copy-video-stream` / `--reencode-video` | 仅 separate，二者互斥；默认 copy。某些组合（如复制流 + 剪辑）会明确拒绝 |
| `--out DIR` | 输出目录 |
| `--name original\|random_suffix\|custom` | 默认 `original`；同目录同名冲突时原命名策略可强制随机后缀，绝不覆盖 |
| `--custom-name NAME` | 仅 `--name custom`；主名会清洗，空/全非法字符拒绝；audio-only 不接受 custom |
| `--concurrency 1..16` | 本任务并发数，不写 GUI 偏好 |
| `--trim START..END` | 帧号闭区间、末帧包含（`0..24` 是 25 帧）；真实探测源 fps/总帧并验证越界；仅单输入；remux 与复制视频快拒绝 |
| `--subtitle PATH`（可重复） | 软封装外部字幕，仅单输入；容器兼容性由引擎校验 |
| `--burn-subtitle PATH` + `--subtitle-style auto\|unified` | 烧录恰好一个外部字幕到画面；需要实际重编码视频；仅单输入；style 仅与 burn 同用；auto 保留 ASS 样式，unified 用统一样式 |
| `--remove-embedded-subtitle N`（可重复） | 仅 remux；N 为 0 基内嵌字幕 ordinal |
| `--json` | stdout 仅 NDJSON；人类进度不混入 |
| `--quiet` | 人类模式不打印普通进度/日志，失败仍可见 |
| `--dry-run` | 冻结并输出计划，不启动编码 |
| `--lang zh-CN\|ja\|en` | 引擎日志/事件文本语言；也接受 `zh/ja/en` |
| `--` | 其后全部是输入路径 |

软字幕与烧录互斥。显式给出不适用或互相冲突的选项是用法错误（退出 2），通常在任何输出目录创建或 FFmpeg 编码之前拒绝；不要通过删掉选项指望程序“自动忽略”。`run` 中显式指定的编码器不可用或没有可用后端是环境类错误（`backend_unavailable`/`no_encoder`，退出 3）；VP9/ProRes 根本没有该硬件则退出 2 `accelerator_not_available`；具体 `code` 见输出。自动模式才允许硬件不可用时回退 CPU。

### 示例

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
```

### `run --json` 输出

- stdout 每行一个 JSON。正常转码事件包括 `run_started`、`task_started`、`batch_started`、`file_started`、`file_progress`、`file_finalizing`、`color_adapted`、`file_finished`、`batch_finished`、`task_finished`、`run_finished`、`log` 等；不同 kind 不必全部出现。
- `file_progress` 含文件 id、`pct`、可能还有 `eta`；`file_finished.outcome` 为 `done/failed/canceled`，失败带 `error.human` 和建议。
- 最后一条固定 `type:"summary"`。字段：`ok`、`exit_code`、`task_id`、`done`、`failed`、`total`、`stopped`、`outputs`。每个输出有 `input/status/final_path/sidecar_path` 或失败 `detail/error`；未完成是 `not_finished`。merge 的 total 是一个交付物，不是片段数。
- 参数错误在 `--json` 下也输出 `{"type":"error","code":...,"message":...,"suggestion":...,"exit_code":2}` 到 stdout。顶层命令分类阶段的部分用法错误可能仍是 stderr 短句，所以退出非 0 时同时读 stderr。

PowerShell 消费方式：

```powershell
& $exe run "D:\clips\a.mp4" --out "D:\out" --json 1> "$env:TEMP\anque-run.ndjson" 2> "$env:TEMP\anque-run.err"
$code = $LASTEXITCODE
$summary = Get-Content "$env:TEMP\anque-run.ndjson" -Tail 1 | ConvertFrom-Json
if ($code -eq 0 -and $summary.ok) { $summary.outputs | ForEach-Object { $_.final_path } }
```

人类模式：进度/日志写 stderr，最终汇总写 stdout。不要靠 stdout 出现“完成”中文判断结果，用退出码与 JSON 状态。

### 运行中控制

`run` 启动后可在 stdin 逐行发送：

| 控制行 | 作用 |
|---|---|
| `pause` | 冻结本进程当前这批活动 FFmpeg 子进程，并阻止启动新子进程 |
| `resume` | 原地恢复同一批冻结进程，不是重启任务 |
| `stop` | 终止子进程（含冻结的）、丢弃未完成暂存；已发布成片保留 |
| `status` | JSON 模式额外输出 `{"type":"status","run":...,"tasks":...}`；人类模式打印状态 |

- `Ctrl+C` 等同请求停止，主循环交给引擎清理后再退出。
- stdin 到 EOF **不等于停止**：重定向自 `NUL` 的脚本会继续到完成。
- 暂停只是会话内冻结活子进程：不保证释放内存、不是磁盘断点、不跨重启、不保证所有硬件编码器解冻表现。退出后未完成部分作废；已发布成片保留。
- 没有跨终端 `pause` 命令或后台常驻服务。

## 6. `session`：多任务与逐文件设置

`session [--json] [--lang zh-CN|ja|en]` 是同一个 exe 内的有状态 REPL。适合多文件各自 trim/字幕、多任务排队、查看/编辑已完成任务、暂停/继续。状态只在当前进程；退出即丢。

- 管道和交互终端都可；`--json` 时每行是 `result`、`error` 或事件对象。
- 每行一条命令；路径有空格用单/双引号包住。**反斜杠是字面量**，Windows 路径原样写，不需要双写。行首 `#` 是注释。未闭合引号报用法错。
- JSON 模式下命令解析/执行出错通常打印 `error` 对象且会话继续（之后可继续命令）；运行中拒绝普通 `quit` 的提示可能写在 stderr。最终进程退出码沿用最后一次运行（0/1/4，见下表）。

### 推荐脚本流程：先 `enqueue` 再 `start`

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

- `out` 用绝对目录；`add` 打印草稿 file id，后续 `trim/subtitles/burn/...` 用这个 id，不是任务 id。
- `enqueue` 冻结当前草稿为任务并打印 task id；之后改草稿不影响已封存任务。JSON 中 `start` 活动时返回的 `lifecycle` 是 `lifecycle_running`；`status` 的 `run.lifecycle` 用同一枚举（如 `lifecycle_paused`、`lifecycle_stopped`）。
- `wait` **阻塞到当前这一轮真正结束**，期间照常输出事件；排在其后的 `tasks/status/quit` 不会提前执行。没有活动运行时立即返回。
- `tasks` 的完成结果留在原槽位：`state:"completed"`、`completion:{done,failed}`。停止后再 `start` 只续跑未完成输入，最终计数累计整个任务的输入。
- 重跑已完成/失败任务：`edit <task-id>` 修改工作副本 → `save`（重新 queued）→ `start`。`cancel` 放弃编辑并恢复原草稿。没有 `requeue-failed` 命令，它会提示走 `edit/save/start`。

### 草稿配方命令

| 命令 | 取值/说明 |
|---|---|
| `template <id>` | 内置模板 id；先选模板再选编码器 |
| `accelerator <auto\|nvidia\|amd\|intel\|cpu>` | 人类友好选择；按当前模板映射并立即真实试跑，成功才固定规范后端键，失败保留原选择并返回错误。`auto` 清除固定选择、恢复自动；省略/auto 推荐 |
| `backend <key\|auto>` | 高级/代理精确键，按上表匹配当前模板；同样真实试跑（不可用报错且不改原选择）。`auto` 清除固定选择、恢复自动 |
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

交互中也可用 `kind remux` 等，但 `run --kind` 的适用性规则同样适用于最终引擎；不适用组合会报错而不是静默忽略。
- `accelerator` 按当前模板立即映射并固定规范键（`template hevc-mp4` → `accelerator intel` 后为 `hevc_intel`）。切换模板到**另一编码族**时引擎会清除固定后端、回到自动：之后转 H.264 要重新 `accelerator intel` 才会固定 `h264_intel`，不会悄悄把 HEVC 的键带过去；同族换封装（如 `hevc-mp4` → `hevc-mkv`）保留。`--json` 中：`accelerator`/`backend <key>` 成功结果为规范键，`accelerator auto` 返回 `auto`，`template` 结果与 `settings.backend` 在未固定或跨族重置后为 `null`。

### 草稿文件与逐文件修饰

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

### 封存任务队列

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

### 运行控制与退出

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
- 要跑两组不同配方：可以在同一会话 `enqueue` 多个不同任务再 `start`；也可分两次调用 exe。会话不持久化到磁盘，不能跨进程查看或操控。

### `session --json` 对象形状

- 命令成功：`{"type":"result","command":"tasks","ok":true,"result":{...}}`。`command` 对 `task show` 等是首词，`subs extract` 是 `subs`；解析时同时看返回内容，必要时用 `--json` 事件流定位。
- 命令失败：`{"type":"error","command":"...","code":"...","message":"...","suggestion":...,"exit_code":...}`；一般 REPL 不中断。
- 引擎事件直接以 `type` 区分，包括 `task_enqueued`、`task_started`、`file_started`、`file_progress`、`color_adapted`、`file_finalizing`、`file_finished`、`task_finished`、`task_failed`、`task_interrupted`、`batch_finished`、`run_started`、`run_finished`、`log`；队列操作还有 `tasks_selection_changed`、`task_reordered`、`tasks_removed`、`task_edit_started`、`task_snapshot_updated`、`task_edit_cancelled`。字幕导出结果以 `subs extract` 的 `result` 为准。
- `file_progress` 是节流后的进度；`file_finished.outcome` 为 `done/failed/canceled`。完成看 `run_finished`、`tasks[].state == "completed"` 和真实产物存在，不只看日志。
- 实际行为以 `& $exe session --json` 与 `docs/CLI.md` 为准；脚本不要依赖日志文本语言。

### 暂停、停止、续跑的最小流程

1. `start` 后等 `file_finished` 第一条 `done`（或等进度到合适位置）再写 `stop`。注意要持续持有子进程 stdin 才能发送控制行；不要关 stdin 后期待用它控制。
2. 等 `run_finished` 且 `stopped:true`；此时 `wait` 结果退出码 4。已发布文件保留，未完成暂存丢弃。
3. 若还要继续，向**同一个活进程**写 `start`，它只跑剩余未完成输入；完成后 `tasks[].completion.done` 是累计值。
4. `pause` 只冻结同一批进程；恢复用 `resume`，终止用 `stop`。这不是断点，进程退出后不能从磁盘恢复冻结编码。

## 7. 退出码与错误处理

| 退出码 | 含义 | 代理动作 |
|---|---|---|
| `0` | 成功；应交付成片已发布（或只读/帮助成功） | 用 summary/文件系统确认产物 |
| `1` | 已进入执行，但有输入编码/校验/发布失败，或任务预检失败记入结果 | 读失败 `error.human/suggestion`、已成功 outputs 保留；修素材/兼容性/配方后再试 |
| `2` | 用法/配方错误：未知命令/选项、缺值、互斥或显式不适用选项、坏范围/枚举、estimate 不支持项 | 修命令行，不要原样重试；读 `code`/`suggestion` |
| `3` | 环境/前置不满足：FFmpeg 不可用、无可用后端、源不存在、输出目录不可用、估算不可用等 | 检查源路径/权限/`encoders`/运行时 |
| `4` | 被停止/Ctrl+C，或仍有输入未完成 | 报告部分完成，列已发布成片；同一活 session 可续跑 |

常见错误 `code`（不是穷尽列表）：`unknown_option`、`inapplicable_option`、`conflicting_options`、`missing_value`、`unknown_template`、`unknown_quality`、`unknown_resolution`、`unknown_audio_format`、`bad_target_size`、`bad_concurrency`、`bad_trim`、`trim_out_of_range`、`missing_custom_name`、`per_file_options_need_single_input`、`copy_video_stream` 组合相关、`trim_in_remux`、`trim_in_video_copy`、`unknown_accelerator`、`accelerator_not_available`、`backend_codec_mismatch`、`backend_unavailable`、`no_encoder`、`ffmpeg_unavailable`、`source_missing`、`subtitle_extract_failed`。会话还有状态类错误（如运行中锁定任务、编辑状态不符、`not_running` 等）。

- 失败不发布未通过校验的文件；不要把“进程退出 0”当成唯一验证，检查最终成片路径和探测结果。
- 返回 `unsupported`/`tone_map_to_sdr` 等色彩策略时按程序结果说明，不声称已保留 HDR；只换封装/复制不可悄悄改成重编码，需要重编码就用支持的 kind/模板。
- `--test-mode` 在正式 release 拒绝是安全边界，不是待修 bug。

## 8. 代理验收清单

1. `--version`/`--help --lang en` 同步退出 0，确认拿对原生 CLI 版本。
2. 合成小样本或用户明确指定的短小样片做首次验证；真实影片只读探测，别把巨大正片直接入队挂机。
3. 用绝对 `--out` 到独立目录；检查 `summary.exit_code`、`summary.ok`、各 output 的 `status/final_path`，必要时 `probe` 成片核对时长/帧数/音轨。
4. 确认源文件大小/哈希未变；失败/停止后仅已发布成片存在，私有暂存不应暴露成最终名。
5. 清理自己的临时 NDJSON、合成样本和输出；不要删用户成片或改写偏好。
6. 更多细节查仓库 `docs/CLI.md` 与 `& $exe --help --lang zh-CN`；仓库地址再列一次：https://github.com/tiny-andr/anque-video-converter
