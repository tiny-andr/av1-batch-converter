---
name: anque-video-converter-cli
description: 用 Anque Video Converter 原生无头 CLI 把视频转成 H.264/H.265/AV1/VP9/ProRes 等格式的 MP4/MKV/WebM/MOV，也能只提取音频、换封装、分离音轨、合并、按帧剪辑、加字幕和估算大小。用户要求转换或压缩视频、把剧集转成 h265/h264 等格式并放到下载目录或指定目录时使用。
---

# Anque Video Converter CLI

日常请求只有一种做法：**一个 PowerShell 工具调用，找程序 → 选输入 → `run` → 读结果，然后停。**

## 日常请求：照抄模板，一次调用

用户说“把这个/这些视频转成 X 格式，放到 Y”（单个文件、一个文件夹、前 N 集、全部）时：

- **第一轮直接发下面这一个 shell/PowerShell 工具调用。** 不要先写“我先看看…”之类的旁白，不要先跑 `--version`、`--help`、`formats`、`encoders`、`probe` 或列目录。
- **只改“可改区”的 5 个变量**，其余原样照抄；在前台等它结束，不要放后台再轮询。耗时取决于素材和硬件：预计超过工具默认超时时，在同一个调用里调大超时，或按参考文件改用后台执行同一条命令。
- **成功 = 退出码 0 + `summary.ok` 为 `true` + 每个 output 的 `status` 为 `done`。** 脚本会对每个成片打印一行 `DONE <final_path> (<大小> MB)`。看到 DONE 就结束：最后只回一条简短结果（`final_path` 原样抄写，可带大小）。不要再 probe 成片、不要 ffprobe、不要算哈希、不要改名或移动。

```powershell
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$ErrorActionPreference = 'Stop'

# ===== 可改区：按用户要求改这 5 行，其余原样照抄 =====
$src      = @('D:\clips')   # 文件夹或文件，可多个；例如 'D:\clips\a.mp4' 或 'D:\clips\剧集'
$firstN   = 3              # 文件夹只取按名称排序的前 N 个；全部取填 $null
$template = 'hevc-mp4'     # 格式对照表见下
$outDir   = Join-Path $env:USERPROFILE 'Downloads'   # 其他目录写绝对路径，如 'D:\out'
$extra    = @()            # 默认留空；只有用户明确要求画质等才加，见速查表
# ===== 以下不用改 =====

# 1) 找程序：环境变量 → 已安装 → 仅在当前目录属于 anque 检出时用仓库构建
$exe = $env:ANQUE_CLI
if (-not $exe) {
  $installed = Join-Path $env:LOCALAPPDATA 'Programs\Anque Video Converter\anque_video_converter.exe'
  if (Test-Path -LiteralPath $installed) { $exe = $installed }
  elseif (Get-Command git -ErrorAction SilentlyContinue) {
    $root = & git rev-parse --show-toplevel 2>$null
    $dev = if ($root) { Join-Path $root 'target\release\anque_video_converter.exe' }
    if ($dev -and (Test-Path -LiteralPath $dev)) { $exe = $dev }
  }
}
if (-not $exe -or -not (Test-Path -LiteralPath $exe)) { throw 'Anque Video Converter not found; see references/cli-reference.md' }

# 2) 选输入：文件夹只取顶层视频文件（与 GUI 相同的 10 种扩展名），按名称排序后取前 N 个
$inputs = @($src | ForEach-Object {
  if (Test-Path -LiteralPath $_ -PathType Container) {
    $vids = @(Get-ChildItem -LiteralPath $_ -File |
      Where-Object { $_.Extension -match '^\.(mp4|mov|mkv|avi|wmv|flv|webm|m4v|mts|m2ts)$' } | Sort-Object Name)
    if ($null -ne $firstN) { $vids = @($vids | Select-Object -First $firstN) }
    $vids | ForEach-Object FullName
  } else { $_ }
})
if ($inputs.Count -eq 0) { throw "没有找到可转换的视频文件：$src" }

# 3) 前台一次 run，stdout 的 NDJSON 与 stderr 分开落临时文件
$log = Join-Path $env:TEMP "anque-run-$PID.ndjson"
$err = Join-Path $env:TEMP "anque-run-$PID.err"
$sw = [Diagnostics.Stopwatch]::StartNew()
& $exe run @inputs --template $template --out $outDir @extra --json 1> $log 2> $err
$code = $LASTEXITCODE
$sw.Stop()

# 4) 读最后一行 summary，按成片路径报告结果
$summary = Get-Content -LiteralPath $log -Encoding UTF8 -Tail 1 | ConvertFrom-Json
Write-Output ("EXE={0} | EXIT={1} | OK={2} | {3:N1}s" -f $exe, $code, $summary.ok, $sw.Elapsed.TotalSeconds)
foreach ($o in @($summary.outputs)) {
  $paths = @($o.final_path, $o.sidecar_path) | Where-Object { $_ }
  if ($o.status -eq 'done' -and $paths) {
    foreach ($p in $paths) { Write-Output ("DONE {0} ({1:N2} MB)" -f $p, ((Get-Item -LiteralPath $p).Length / 1MB)) }
  } else { Write-Output ("NOT_DONE {0}: {1}" -f $o.input, ($o | ConvertTo-Json -Compress -Depth 6)) }
}
if ($code -ne 0 -or -not $summary.ok) {
  Write-Output '--- 未成功：summary / error 行 ---'
  Write-Output ($summary | ConvertTo-Json -Compress -Depth 8)
  Write-Output '--- stderr 末尾 ---'
  Get-Content -LiteralPath $err -Encoding UTF8 -Tail 8 -ErrorAction SilentlyContinue
}
Remove-Item -LiteralPath $log, $err -ErrorAction SilentlyContinue
```

### 可改区怎么填

**`$template`（格式对照）**

| 用户说的 | `$template` |
|---|---|
| h265 / H.265 / HEVC / x265 + mp4 | `hevc-mp4` |
| h265 / HEVC + mkv | `hevc-mkv` |
| h264 / H.264 / AVC / x264 + mp4，或只说“转成 mp4” | `h264-mp4`（也是默认） |
| h264 + mkv | `h264-mkv` |
| av1 + mp4 / mkv / webm | `av1-mp4` / `av1-mkv` / `av1-webm` |
| vp9 + webm / mkv | `vp9-webm` / `vp9-mkv` |
| prores + mov | `prores-mov` |

- 质量：用户没提就不写（默认 `medium`）；明确说“高质量/高画质”才设 `$extra = @('--quality','high')`，明确要低质量小体积才用 `'low'`。
- 编码器：默认两个都不写（`auto`：真实试跑、硬件优先、不可用回退 CPU）。用户明确点名才加 `--accelerator cpu|intel|nvidia|amd`；**绝不手写 `--backend`**，也不要先跑 `encoders`。
- 用户说转就全部转：不要因为源本身已是 HEVC/MP4 就跳过、改名或换配方。

**`$src` / `$firstN`（输入）**

| 用户说的 | 写法 |
|---|---|
| 单个文件 `D:\clips\a.mp4` | `$src = @('D:\clips\a.mp4')` |
| 几个指定文件 | `$src = @('D:\clips\a.mp4','D:\clips\b.mkv')` |
| 文件夹 + 前 3 集 / 前 N 个 | `$src = @('D:\...\文件夹')`；`$firstN = 3` |
| 第 1 集 / 只转第一个 | `$firstN = 1` |
| 所有集 / 全部 / 整个文件夹 | `$firstN = $null` |
| 没给路径，就是指当前目录 | `$src = @((Get-Location).Path)` |

文件夹默认只看顶层，只数 10 种视频扩展名（`.xml`、图片、字幕不计入“前 N 集”），按名称排序。需要递归子文件夹时见 `references/cli-reference.md`。

**`$outDir`（目的地）**

- “下载目录 / 下载 / Downloads” → `Join-Path $env:USERPROFILE 'Downloads'`（通常是当前用户的 `Downloads`，保持模板默认）。
- 用户给了其他目录 → 写成带引号的绝对路径，如 `$outDir = 'D:\output'`。始终传绝对路径。
- 同名文件由程序自动换名，绝不覆盖；不要预先检查或改名。

**`$extra`（其他常见需求，模板其余部分不动）**

| 需求 | 写法 |
|---|---|
| 日常单文件 / 批量同配方 | `@()`（默认） |
| 高质量 | `@('--quality','high')` |
| 限制到 1080p（只缩不放） | `@('--resolution','1080p')` |
| 压到约 50 MiB | `@('--target-size','50')` |
| 音量尽量一致 | `@('--loudness')` |
| 只提取音频 | `@('--kind','audio-only','--audio-format','flac')`（格式 `m4a/mp3/flac/wav/opus`，默认 `mp3`） |
| 只换封装不重编码 | `@('--kind','remux')`（可加 `'--remove-embedded-subtitle','0'`） |
| 只要画面、不要音轨 | `@('--kind','video-only')` |
| 画面 + 独立音轨文件 | `@('--kind','separate','--audio-format','m4a')`（默认复制视频流；剪辑或重编码才加 `'--reencode-video'`） |
| 按顺序合并成一个文件 | `$src = @('D:\p1.mp4','D:\p2.mp4')`；`$extra = @('--kind','merge')` |
| 帧区间剪辑（单文件） | `@('--trim','0..24')`（帧号闭区间，末帧包含，`0..24` 是 25 帧） |
| 加外挂软字幕（单文件） | `@('--subtitle','D:\a.srt')` |
| 把字幕烧进画面（单文件） | `@('--burn-subtitle','D:\a.srt','--subtitle-style','unified')`（`auto` 保留原样式） |
| 用户明确要求自定义成片名 | `@('--name','custom','--custom-name','成片 01')` |

多文件各自不同的剪辑/字幕、排队与暂停 → `session` REPL，例：`@('template hevc-mp4','out D:\out','add "D:\a.mp4" "D:\b.mp4"','trim 1 0..24','enqueue','start','wait','quit') | & $exe session --json`。细节读参考文件。

## 硬规则（都是提速和防错关键）

1. **成功后立刻停。** 引擎已做编码前探测、HDR 自动映射、失败/非空检测、目标大小上限、首帧色彩检查、私有暂存与原子发布；源文件只读。不要再 `probe` 成片，不要调用外部 `ffprobe`/`ffmpeg`，不要 `-count_frames` 或全量解码，不要 `Get-FileHash`/SHA-256 或比较修改时间，不要为“验证”重编码或跑第二次 `run`。额外核对不是免费的：对 4K 素材全量解码数帧的耗时可能接近甚至超过编码本身。
2. **只有这几种情况才调查**：退出码非 0、`summary.ok` 不是 `true`、某个 output 的 `status` 不是 `done`；或任务本身需要媒体属性（用户问时长/分辨率/有没有字幕/是不是 HDR，或要算帧区间）；或用户明确要求检查/验证成片。日常转码不在其列。
3. **成片名跟随源文件名，由程序决定。** 源名标着 `-AVC` 的片子转成 HEVC 后仍以原名发布，这是正常策略；**绝不** `Rename-Item`/`Move-Item` 已发布的成片，报告 `final_path` 原样。只有用户明确要求自定义名字时才用命名选项。
4. **不找程序、不试探环境。** 不递归搜索磁盘或目录（用 `Get-ChildItem -Recurse` 扫盘符根目录、`Program Files`、`AppData`、桌面、文档等一律禁止）。程序位置只按模板的三个确定性候选；候选存在就直接 `run`，不先 `--version`/`--help`/`formats`/`encoders`/`probe`。
5. **不猜、不拼参数。** 不手选 `--backend`；不发明 CLI 没有的选项；清晰的需求直接做，不问“要什么画质/编码器吗”之类的确认。

## 出错了怎么办

| 退出码 | 含义 | 你要做的 |
|---|---|---|
| `0` | 成功（配合 `ok:true` 且 outputs 都是 `done`） | 直接报 `final_path`，结束 |
| `1` | 已开始执行，但有输入失败/预检失败 | 读失败项的 `error.human` / `error.suggestion`；已 `done` 的照常报告；修原因再试 |
| `2` | 用法/配方错误（未知选项、互斥、不适用、坏值） | 按 `code`/`message`/`suggestion` 修参数；不要原样重试 |
| `3` | 环境/前置不满足（源不存在、输出目录不可用、FFmpeg/编码器不可用） | 核对路径、权限和程序位置；需要时查参考文件的 `encoders` 与安装说明 |
| `4` | 被停止或仍有输入未完成 | 如实报告部分完成，只列已发布成片的 `final_path` |

失败时脚本会打印最后一行 JSON 和 stderr 末尾；退出码 2/3 的 stdout 可能是一行 `type:"error"` 而不是 summary。错误码全表和排障步骤见参考文件。

## 参考（按需再读）

- 本 skill 同目录 `references/cli-reference.md`：完整选项表，`--accelerator`/`--backend` 规则，`estimate`、`subtitles`，remux/audio-only/video-only/separate/merge 语义，完整 `session` REPL，NDJSON 对象形状，退出码/错误码，安装构建与排障，PowerShell `&` 等细节。日常转换不要加载它。
- 仓库深度手册：[docs/CLI.md](https://github.com/tiny-andr/anque-video-converter/blob/main/docs/CLI.md)；仓库：https://github.com/tiny-andr/anque-video-converter
