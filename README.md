<div align="center">

<img src="assets/ink-portrait/auresnap-motion-preview.gif" width="156" alt="AureSnap 青玉流光动态标志">

# AureSnap

**基于 Rust 与 Direct2D 打造的 Windows 原生极速截图、贴图、离线 OCR、滚动长截图与双语翻译工具**

[![Version](https://img.shields.io/github/v/release/sunshineBoy-code/AureSnap?label=Version&color=086960&style=flat-square)](https://github.com/sunshineBoy-code/AureSnap/releases/latest)
[![Platform](https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078d4?style=flat-square&logo=windows)](https://github.com/sunshineBoy-code/AureSnap/releases/latest)
[![Built with](https://img.shields.io/badge/Built%20with-Rust%20%2B%20Direct2D-dea584?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/License-MIT-green?style=flat-square)](LICENSE)
[![CI](https://github.com/sunshineBoy-code/AureSnap/actions/workflows/ci.yml/badge.svg)](https://github.com/sunshineBoy-code/AureSnap/actions/workflows/ci.yml)

</div>

---

## 立即下载（Download）

单文件绿色免安装，无需任何第三方运行时依赖，双击即可使用。

- **直接下载 Windows 64位单文件版**：[AureSnap.exe (Latest)](https://github.com/sunshineBoy-code/AureSnap/releases/latest/download/AureSnap.exe)
- **SHA-256 校验文件**：[AureSnap.exe.sha256](https://github.com/sunshineBoy-code/AureSnap/releases/latest/download/AureSnap.exe.sha256)
- **全部历史版本**：[GitHub Releases](https://github.com/sunshineBoy-code/AureSnap/releases)

> 下载后可在 PowerShell 中运行 `Get-FileHash .\AureSnap.exe -Algorithm SHA256` 与 `.sha256` 校验文件比对完整性。

---

## 核心特性

| 模块 | 能力亮点 |
| :--- | :--- |
| **极速捕获与色彩** | 基于 DXGI Desktop Duplication 持久缓存与自动降级机制，原生兼容 **HDR 10-bit（R10G10B10A2 / F16）** 与多显示器混合 DPI，按下热键毫秒级定格画面。 |
| **智能窗口识别** | 自动枚举桌面顶层与子窗口边界，鼠标悬停即可高亮吸附目标窗口或控件区域，支持自由拖拽微调选区。 |
| **像素放大镜取色** | 选区与悬停时实时显示高倍率像素放大镜，支持 HEX / RGB 颜色值读取，无需框选，按 `Shift` 切换复制格式，按 `C` 复制当前色值。 |
| **矢量标注引擎** | 内置矩形、椭圆、箭头、直线、画笔、**荧光笔**、马赛克、序号与文字工具；按住 `Shift` 绘制正圆/正方形/水平垂直线；文字工具原生支持**中文 IME 候选框实时跟随**。 |
| **独立 Direct2D 贴图 & 实况文字** | 独立硬件加速桌面置顶窗口，支持截图贴图与**剪贴板纯文本便签**；内置对标 PixPin 的**实况文字（Live Text）自由划选复制**，后台无感完成 OCR 词块定位，悬停自动切换工字光标，直接拖拽框选文字按 `Ctrl+C` 复制或右键翻译（按住 `Alt` 强制拖动窗口）；支持滚轮缩放、透明度调节、**缩略图折叠/展开**以及**鼠标穿透（Click-Through）**。 |
| **WinRT 离线 OCR** | 直接调用 Windows 内置 WinRT `Windows.Media.Ocr` 引擎，纯本地离线高精度识别中英文与多语言文字，零云端延迟、保护隐私。 |
| **多源双语翻译** | 支持多种翻译源下拉自由切换（`自动优选 / 内置联网 / Google / 有道 / MyMemory / DeepL / OpenAI`），双语结果浮窗顶部支持即时切换翻译源与目标语言（自动或 12 种目标语言）并记住偏好引擎；兼容 DeepL 免费/专业 Key 及 DeepSeek、硅基流动、本地 Ollama 等 OpenAI 兼容接口。 |
| **抗固定顶栏滚动长截图** | 手动滚动、自动拼接，支持实时预览、多步撤销、向上拼接和超长图分段保存和可选自动滚动，智能过滤固定导航栏（Sticky Header）与重复帧，流畅输出高清长图。 |
| **图形化快捷键设置** | 在「设置中心 → 快捷键」中点击「保存并设置快捷键」，即可录制全部 12 项全局与选区快捷键，支持冲突检测、一键恢复默认和保存后立即生效。 |
| **轻量驻留与维护** | 系统托盘低内存驻留，支持**开机自启**、TOML **配置热重载**（修改即生效）以及基于 GitHub Releases 的**自动检查更新与无感自更新**。 |

---

## 快捷键一览

### 全局热键（可在设置中心的「快捷键」页或配置文件中自定义）

| 快捷键 | 功能说明 |
| :--- | :--- |
| `F1` | 启动区域截图 / 窗口智能捕获 |
| `F2` | 启动滚动长截图（抗固定顶栏自动拼接） |
| `F3` | 将剪贴板中的图片或纯文本直接贴图到桌面（便签模式） |

### 截图选区与标注快捷键（默认键位，均可在「快捷键设置」中自定义）

| 快捷键 | 功能说明 |
| :--- | :--- |
| 选区工具栏 `AI` | 提取表格（TSV）、公式（LaTeX）或围绕当前选区连续提问 |
| `O` | 使用所选识别服务提取选区文字，在结果窗口中查看或复制 |
| `T` | 对当前选区执行 OCR + 双语翻译（结果弹窗/复制） |
| `L` | 从当前选区发起滚动长截图 |
| `V` | 回到选择模式，点击标注轮廓、笔迹、序号或文字选中。重叠时优先选中上层对象 |
| 拖动 / 方向键 | 移动选中的标注；未选中标注时移动截图区域。方向键每次移动 1 像素，按住 Shift 为 10 像素 |
| `Ctrl + 方向键` / `Alt + 方向键` | 分别微调右边和下边 / 左边和上边，可配合 Shift |
| `+` / `-` / `Delete` | 放大、缩小或删除所选标注。选中后也可用工具栏修改适用的颜色和线宽 |
| 双击文字 | 在选择模式重新编辑，Enter 确认，Esc 取消。空文本保留原文，删除请用 Delete |
| `R` | 框选前恢复上次普通截图的区域，亦可右键托盘选择「更多 → 重复上次截图区域」。仅本次运行有效，重新抓取屏幕，不复用旧图和标注 |
| 按住空格 | 已框选后临时显示放大镜，显示十字准星、屏幕坐标、HEX 和 RGB |
| `C` | 复制箭头指示的色值，Shift 切换 HEX / RGB |
| `Shift`（按住） | 约束矩形为正方形、椭圆为正圆、直线/箭头为 45° 步进对齐 |
| `Ctrl + Z` / `Ctrl + Y` | 撤销 / 重做上一步矢量标注 |
| `Ctrl + C` / `Enter` | 将当前选区（含标注）复制到剪贴板并退出截图 |
| `Ctrl + S` | 另存为 PNG / JPEG 图片（默认命名 `AureSnap_YYYYMMDD_HHMMSS.png`） |
| `Ctrl + T` | 将当前选区直接固定为桌面贴图窗口 |
| `Esc` / 右键 | 取消当前工具或退出截图模式 |

### 桌面贴图窗口（Pin）快捷键与交互

| 操作 / 快捷键 | 功能说明 |
| :--- | :--- |
| 左键拖动（文字区按住 `Alt`） | 移动贴图窗口位置；鼠标悬停贴图文字自动切换工字光标，直接左键拖拽即可划选实况文字 |
| 右键菜单（选中文字） | 一键「复制选中文字」或「翻译选中文字」 |
| 鼠标滚轮 | 等比缩放贴图尺寸 |
| `Ctrl + 滚轮` | 调节贴图窗口透明度 |
| 双击左键 | 关闭展开的贴图，双击缩略图则恢复展开 |
| `Shift + 双击左键` | 在正常贴图与缩略图之间切换 |
| `Alt + X` / 右键菜单 | 切换**鼠标穿透**模式（可穿透点击下层窗口） |
| `Ctrl + C` / `Ctrl + S` | 复制贴图内容 / 保存贴图到本地文件 |
| `Esc` / 中键点击 | 关闭当前贴图窗口 |

---

## 滚动长截图

1. 按默认快捷键 F2 框选区域，或在普通选区按 L。等待工具栏显示「在选区内滚动」。
2. 把指针放在内容上，向上或向下滚动。首次成功拼接后锁定该方向。自动滚动前可以点击工具栏的方向按钮切换向上或向下。预览优先放在右侧，空间不足时换边，四周没有空位时只显示工具栏。空格切换自动与手动，自动模式下请把鼠标移出工具栏。
3. 画面失配时，缓慢反向回滚到有重叠的位置，匹配后自动恢复手动拼接。可连续点击「撤销」，最多回退 20 步（按 96 MiB 预算动态调整，至少保留最近一步）。手动回滚到预览的拼接位置，按空格继续。
4. 双击选区或预览、按 Enter 或点击「复制」完成。Ctrl+S 保存，Ctrl+T 贴图，Esc 取消。

选区最小为 16×16 像素。部分应用只接受整格滚轮，若滚动一次跳过整个选区，请增加选区高度，确保前后画面重叠。

**超长图导出**：长截图最多 200 帧、65,535 像素高，画布按宽度限制到约 256 MiB。高度超过 8,192 像素时，手动保存可选择整张或分段。分段文件按从上到下的顺序编号，例如 `长图_001.png`、`长图_002.png`，同名文件不会被覆盖。自动保存仍写入整张图片。超过 16,384 像素高的图片贴到桌面时会自动分成多张。

## 截图历史与贴图恢复

在「设置中心 → 通用」中分别开启，两项默认关闭。记录使用当前 Windows 用户的 DPAPI 加密，不会上传云端。关闭相应开关并保存会清除对应记录，不影响手动保存或自动保存的文件。

- 右键托盘 → **截图历史**，可按时间浏览、预览、复制、贴图、另存、删除或清空。记录普通截图和长截图的复制、贴图及成功手动保存操作。取消截图、取色、OCR、AI 和从剪贴板贴图不会新增记录。
- 历史位于 `%APPDATA%\jietu\history`，保留最近 30 张且合计不超过 256 MiB。单图未压缩像素超过 128 MiB 时跳过记录。文件名含本地截图时间。
- 历史在后台依次编码、加密和写入。最多排队 4 张，含正在处理的原图合计不超过 128 MiB，超过限制时跳过本次历史并提示。打开或清空历史、正常退出时会等待待写入任务完成。关闭历史时若文件被占用，解除占用后保持关闭并重启可重试清理。
- **贴图恢复**在正常退出时保存仍打开的贴图，优先保留较新的贴图，最多 20 张、合计 128 MiB 未压缩像素。下次启动恢复位置、缩放、透明度、旋转、翻转与折叠状态，恢复成功后移除快照。鼠标穿透不恢复，以免窗口无法操作。强制结束进程或异常退出不保证恢复。

## 稳定性与排障

- 修改识别原文后，旧译文会清空，尚未返回的旧结果会被忽略。点击翻译可重新生成译文。
- 快捷键注册成功后才会保存配置。遇到冲突或写入失败时，程序会尝试恢复原快捷键并提示原因。
- 本地崩溃日志位于 `%APPDATA%\jietu\crash.log`。程序尽可能记录 Rust panic 或未处理的 Windows 异常，只写入时间戳、版本、源码文件名及行列号或异常代码，不写入截图、问答、密钥或错误正文，不自动上传。启动时若日志达到 256 KiB，会轮换并保留一份 `crash.log.1`。强制结束进程、突然断电等情况可能没有日志。

## 配置说明

左键单击右下角的托盘图标即可打开「设置中心」。在「通用」页可调整开机自动启动，在「快捷键」页可编辑快捷键。

右键单击托盘图标可直接截图、滚动长截图、贴出剪贴板内容、查看截图历史、打开设置中心或退出。「更多」中可检查更新和管理配置。有上次截图区域时可重复截图，有贴图时可取消全部贴图的鼠标穿透或关闭全部贴图。

在「通用 → 界面主题」选择跟随系统（默认）、浅色或深色，设置窗口会即时预览。点击「保存」将主题应用到整个程序，取消并放弃修改则保留原设置。也可在配置文件中将 `theme` 设为 `system`、`light` 或 `dark` 后重新加载。取色、截图和贴图的原始像素不受影响。系统文件选择框和菜单仍由 Windows 绘制。

设置中心使用 Direct2D 绘制卡片和按钮，无法使用时回退到 GDI。拖动设置中心、截图历史或截图 AI 窗口边缘可调整大小，双击标题栏可最大化或还原。

### 截图 AI

1. 在设置中心的「文字识别」或「翻译服务」中切换至「自定义」，点击「服务商预设」。可选 OpenAI、通义千问（北京）、智谱 GLM、硅基流动、本机 Ollama 和自定义地址。翻译页另提供 DeepSeek。切换到不同地址会提示清空原密钥。
2. 按需输入密钥，点击「获取模型」并确认。程序从兼容接口的 `/models` 自动读取模型列表，选择后填入模型名。此请求不上传图片。列表可能包含非视觉模型，请在文字识别页选择支持图片输入的模型。若接口不提供列表，请手动填写。预设是可编辑的起点，实际可用性取决于地区、账户权限及本机安装情况。
3. 点击「测试连接」并保存。框选截图后点击工具栏 **AI**，选择表格、公式或发送问题。每次发送前都会显示服务地址和模型。仅使用文字识别页配置的视觉模型，可能产生费用。

| 操作 | 结果与注意事项 |
|---|---|
| 识别表格 | 返回制表符分列的 TSV。粘贴前将电子表格目标区域设为文本格式，避免公式被执行。 |
| 识别公式 | 返回 LaTeX 源码，建议复核符号、上下标和矩阵。 |
| 截图问答 | 每次发送当前选区和问题，追问会带上最近三轮问答。清空对话或关闭窗口会丢弃本地对话上下文。表格和公式任务不发送问答记录。 |

翻译支持简体中文、英语、日语、韩语、法语、德语、西班牙语、意大利语、葡萄牙语、俄语、荷兰语和波兰语。自动模式仍为中英互译，内置有道仅支持原有四种目标语言。

### 服务与隐私

- **文字识别**默认使用 Windows 本地 OCR。选择「自定义」后，填写支持图片输入的模型名称、请求地址和可选的 API Key。主动识别或翻译截图时，图片会发送给该服务。贴图后台实况文字仍在本地识别。
- **翻译服务**可选择目标语言和内置联网翻译源，或选择「自定义」并填写文字模型参数。按 `T` 会先识别，再把识别出的文字发给所选翻译服务。自定义接口失败时不会转发到公共服务。
- 两页均支持 Chat Completions 地址，例如 `https://api.openai.com/v1/chat/completions`，也可填写以 `/v1` 结尾的地址。远程服务须使用 HTTPS，本机可用 `http://127.0.0.1:端口/v1`。点击「测试连接」可验证未保存的参数。确认后会发送程序生成的空白图片或 Hello 文本，服务商可能收费。
- **密钥保护**：从 v1.2.2 开始，OCR、翻译和 DeepL 密钥使用当前 Windows 用户的 DPAPI 加密。启动时自动迁移旧明文密钥。请勿分享配置文件。换电脑、换账户或降级前请另行保管密钥，必要时清空配置中的密钥字段并重新输入。
- 自定义更新源需提供 SHA-256 校验值或校验文件地址，否则程序会拒绝自动安装。

- **延迟截图**默认关闭。选择 3、5 或 10 秒后，按普通截图快捷键开始等待，再按一次取消。滚动截图独立启动。
- **自动保存**默认关闭。选择已有的保存文件夹并勾选自动保存后，复制或贴出普通截图、长截图时会额外保存图片。手动另存、取消、取色和 OCR 不触发自动保存。文件不会自动清理，请注意磁盘空间与隐私。

配置文件位于 `%APPDATA%\jietu\config.toml`，首次运行自动生成。右键托盘选择「更多 → 打开配置文件」可手动编辑。保存后选择「更多 → 重新加载配置」即可生效。部分字段留空或省略时自动使用默认值。

```toml
# 全局热键（支持 Ctrl / Alt / Shift / Win 组合，如 "Ctrl+Shift+A"）
capture_hotkey = "F1"
scroll_hotkey = "F2"
pin_hotkey = "F3"

# 保存与标注默认参数
auto_save = false
capture_history = false
restore_pins = false
save_directory = ""
capture_delay_secs = 0  # 0、3、5 或 10
default_save_format = "png"   # 可选 "png" 或 "jpeg"
jpeg_quality = 92
default_color = "#FF3B30"
default_stroke_width = 3.0
default_font_size = 18.0
mosaic_block_size = 10

# 贴图缩放与透明度步进
pin_zoom_step = 0.1
pin_opacity_step = 0.1

# WinRT 离线 OCR（"auto" 自动跟随系统语言，或指定如 "zh-Hans-CN"、"en-US"）
ocr_language = "auto"

# 双语翻译配置
# translate_api_url 留空时自动使用内置 WinHTTP 免 Key 翻译通道
translate_target_lang = "auto"   # "auto"（中英互译）、"zh"、"en" 等
translate_api_url = ""           # 例如 "https://api.openai.com/v1/chat/completions"
translate_api_key = ""           # 自定义 OpenAI 兼容 API Key

# 滚动长截图参数
scroll_max_frames = 30
scroll_delay_ms = 260

# 自动更新配置
update_repo = "sunshineBoy-code/AureSnap"
update_manifest_url = ""
auto_check_updates = true
```

---

## 从源码构建

### 环境要求

- Windows 10 / 11 (x64)
- [Rust 工具链](https://rustup.rs/)（Stable 1.75+，`x86_64-pc-windows-msvc`）
- Visual Studio C++ Build Tools（包含 Windows 10/11 SDK）

### 构建与验证

```powershell
# 克隆仓库
git clone https://github.com/sunshineBoy-code/AureSnap.git
cd AureSnap

# 运行单元测试
cargo test

# 运行 Clippy 静态检查（零警告要求）
cargo clippy --all-targets -- -D warnings

# 编译 Release 单文件可执行程序（输出 AureSnap.exe）
cargo build --release
```

---

## 贡献指南

本仓库的 `main` 分支已启用分支保护规则，**禁止直接向 `main` 推送提交**：

1. 从 `main` 检出功能或修复分支（如 `git checkout -b feat/your-feature`）。
2. 完成修改后，确保本地通过 `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings` 与 `cargo test`。
3. 推送分支并创建 Pull Request，等待 GitHub Actions `CI / verify` 检查全部通过并完成代码评审后合并。

## 开源协议

AureSnap 采用 [MIT 许可证](LICENSE)。
