<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/media/logo-dark.svg">
  <img src="docs/media/logo.svg" alt="" width="72">
</picture>

<h1>Agent Screen</h1>

<p><a href="README.md">English</a> · <strong>简体中文</strong></p>

<p><strong>给每个 AI agent 配一块专属屏幕。</strong><br>
agent 在独立的虚拟显示器里操作你本机的真实 app，你照常使用自己的桌面。可在一旁实时查看，随时点进去接手。</p>

<p>
<a href="https://agentscreen.app">官网</a> ·
<a href="#安装">安装</a> ·
<a href="https://agentscreen.app/download">下载</a> ·
<a href="docs/clients.md">MCP 客户端</a> ·
<a href="https://glama.ai/mcp/servers/Fanzzzd/agent-screen">Glama MCP</a> ·
<a href="docs/DEVELOPMENT.md">开发指南</a>
</p>

[![Latest release](https://img.shields.io/github/v/release/Fanzzzd/agent-screen?label=release)](https://github.com/Fanzzzd/agent-screen/releases/latest)
[![CI](https://github.com/Fanzzzd/agent-screen/actions/workflows/ci.yml/badge.svg)](https://github.com/Fanzzzd/agent-screen/actions/workflows/ci.yml)
[![MIT license](https://img.shields.io/github/license/Fanzzzd/agent-screen)](LICENSE)

</div>

```sh
brew tap fanzzzd/agent-screen
brew trust fanzzzd/agent-screen
brew install --cask agent-screen
```

也可[下载经公证的 DMG](https://agentscreen.app/download) · 打开 Agent Screen，在设置里点击 **一键接入全部（Connect All Detected）**（详见[安装](#安装)）。

![你在编辑器和电子表格里照常工作，而传统 agent 会抢走你的指针。Agent Screen 把每个 agent 放到各自独立的显示器上，你的指针纹丝不动。当某个 agent 需要登录求助时，你点进去接手、完成登录再交还给它。](docs/media/demo.gif)

<sub>Agent Screen 行为演示动画，基于真实界面与仓库测试会话录制制作。更多信息见 [agentscreen.app](https://agentscreen.app)。</sub>

使用前台电脑操控（computer use）时，agent 点击的同时会驱动你的真实鼠标和键盘，你只能停下手头工作等它跑完。Agent Screen 为每个 agent 会话分配独立的虚拟显示器，并通过 SkyLight 与辅助功能（Accessibility）在后台投递输入，你可以从菜单栏随时实时观看。

**早期开发阶段（`0.1.x`）。** GitHub Releases、Homebrew 和 Sparkle 更新较频繁，`main` 分支可能领先于最新 DMG。另见 [CHANGELOG.md](CHANGELOG.md) 与[已知限制](#已知限制)。

| | Agent Screen | 前台电脑操控（如 Claude） | 宿主机后台驱动（`cua-driver`、Codex App） | 虚拟机（`Cua Spaces`、UTM、Tart） |
| --- | --- | --- | --- | --- |
| 保留你的鼠标和键盘 | 支持（后台优先；需要指针的 app 会先询问） | 不支持 | 支持（已适配的 app） | 支持 |
| 使用本机真实 app、登录态、VPN 与本地构建 | 支持 | 支持 | 支持 | 需另行配置或迁移 |
| 每个会话独立离屏显示器 | 支持（单会话最多 4 块） | 不支持 | 不支持（宿主机桌面窗口） | 每个会话一台虚拟机 |
| 兼容任意 MCP agent | 支持 | 仅限 Claude | `cua-driver`：支持；Codex App：仅限 Codex | 取决于运行时 |
| 实时查看与接手 | 菜单栏 Peek、求助卡片、接手 | 直接看主屏 | 浮层 / CLI | 虚拟机窗口 |
| 操作系统级安全沙盒 | 不提供（以当前用户身份运行） | 不提供 | 不提供 | 提供 |

<sub>后台输入方案移植自 [trycua/cua](https://github.com/trycua/cua)（MIT）。详见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。</sub>

## 核心能力

- **每个会话独立虚拟显示器。** 支持多个 agent 同时操作不同 app，单会话最多开 4 块显示器（共享同一个 app 的会话自动轮流操作）。子 agent 共享父会话的显示器。在 Mac 上，agent 结束一块显示器后，若应用已转交给同一会话的另一块显示器，稍后打开的窗口也会跟过去。你手动关闭显示器时，Agent Screen 会停止跟踪这些窗口。Agent 显示器自动停放在屏幕顶部一角之外，避开你的光标。Google Chrome 会自动使用独立的 agent 配置档，不影响你日常用的浏览器。

- **Peek 与网页预览。** 悬停或点击菜单栏图标，Peek 会实时展示所有显示器画面；你也可以在浏览器里打开只读的本地 `127.0.0.1` `preview_url`。在 macOS 菜单栏选择“停止共享”后，Peek 和 Viewer 会停止显示实时画面，该显示器的网页预览链接也会失效。要重新共享，请关闭这块显示器并新建一块。Agent 可将显示器画面录制为 MP4，保存在 `~/Movies/Agent Screen`，包含应用音频与指针回放。

- **Mac 上的 Viewer 侧栏。** 有两块以上 Agent 显示器时，Viewer 右侧会实时列出它们，并显示任务名和由谁控制。点击即可切换。浏览列表时，Agent 会继续工作。你自己的屏幕不会出现在这里。

- **接手与求助。** 在 Viewer 里点击画面，agent 就会暂停等待。当你点击 **让 … 继续（Let … Continue）**、在对话里明确告知，或 agent 确认你已完成这一步后，它会自动恢复。当 agent 遇到卡点或需要确认时，会在菜单栏下方弹出求助卡片。

- **Viewer 中的点击与拖拽。** 光标移入 Viewer 画面后，系统指针只切入 Agent 显示器一次，同时在 Viewer 内同步绘制当前系统光标样式，让点击、拖拽、滑块、弹出菜单和悬停状态都能按原生方式响应。在后台文本框或链接上停留时，Viewer 可根据控件的辅助功能角色显示对应光标，无需激活应用。在同一个输入框或链接内微移时，光标保持原有形状。按住左键移动不足 3 点时，按钮会在按下的位置收到松手事件。左键点击画面中的空白壁纸不会触发系统的显示桌面功能。移出画面、遇到遮挡窗口，或按下 `Cmd+Tab` / `⌃⌥⌘.` 时，指针会自动回到你屏幕上的对应位置。

- **辅助功能控件直控。** agent 可以直接按按钮、选菜单、调节滑块，还能按名称选择受支持的折叠下拉菜单或网页选择框。遇到不支持的控件或跨窗口拖拽，会自动回退到后台点击或经用户批准的输入队列。

- **窗口移交与轮用。** 你可以直接把窗口拖进 Agent 显示器，或给会话授予可随时撤销的窗口授权。你移交出去的窗口会在显示器结束时自动还回原处。如果原显示器已断开，窗口会回到你其他可用的屏幕上。你在 Peek 中自行创建的 Agent 显示器上的窗口仍算作你的窗口。Agent 会通过卡片请求或按你的自主模式取用。只有原显示器仍开着且没有会话占用，窗口才会回到那里。多个会话共享同一 app 或窗口时，会通过轮用（Window Turn）和轮流输入（App Turn）自动排队协调。如果 agent 等待松开鼠标键超时，可以重试 `left_mouse_up`。接手或新的按下操作也会在 app 最后收到的位置重试松开。

- **按需添加手机。** 在 Peek 点击“添加设备”查找手机或模拟器。未添加设备时，打开 Peek 不扫描手机。Agent 也可以通过 `use_display` 发起一次查找。点击“添加并允许”会记住所选设备，并允许本次控制。后续请求按自主模式处理。升级后，曾自动发现的本地设备需要手动添加一次。

- **连接方式。** 使用网络连接 Android 时，展开“局域网 · Tailscale · EraMesh”，连接地址后再添加设备。硬件序列号相同的 Android 连接归到同一台设备下。使用“iPhone 镜像”时，确认对应的 USB 手机或单独添加镜像窗口。窗口关闭后关联失效。在“管理”中可以切换连接或移除整台设备。切换会结束当前控制，掉线时不会自动改用其他连接。

- **支持的手机屏幕。** agent 可通过 `use_display` 操控 Android 真机与模拟器、USB 连接的 iPhone、iPhone 镜像以及已启动的 iOS 模拟器。USB 控制需要 iOS 27 或更高版本，使用 CoreDevice，无需安装 Xcode。较早版本的 iPhone 可在支持时使用“iPhone 镜像”。agent 通过截图和坐标操作 iOS，Android 还提供带编号的元素树。agent 可以直接按截图坐标点击。元素编号过期时，重新读取元素树后再按编号操作。CoreDevice 会话期间 USB 断开后，三分钟内重新接入同一台 iPhone 即可恢复。断开期间无法输入或截图。应用内置 ADB 和 scrcpy。Android 和 CoreDevice 串流最高可达 60 fps，Peek 与 Viewer 均支持直接触控与实体按键。

- **手机连接设置。** 在菜单栏点开手机卡片，按 Viewer 提示操作。点“复制给 agent”可复制一段英文排查说明，包含应用构建版本、连接方式、可识别的系统版本和当前阶段，不含设备名称、序列号、网络地址或原始报错。需要原始报错时，点“查看详情”再点“复制详情”。其中可能包含网络地址，分享前请检查内容。

- **应用笔记。** agent 会按 bundle id 为每个 app 记录简短的操作笔记：哪些控件支持后台点击、常用快捷键和避坑做法。下一次会话首次查看该 app 窗口时会直接拿到笔记，省去盲点试错。内置笔记已覆盖微信与企业微信。你可以在“设置 > 应用笔记”中随时查看、删除或重置，笔记绝不保存聊天内容、个人数据或凭证。

- **自主模式。** 设置提供三档模式：**询问（Ask）** 为默认模式。**自动（Auto）** 模式下，agent 取用窗口前要等窗口闲置满 2 分钟，借用键鼠前要等键鼠空闲满 5 秒，并在锁定输入前给出 400 ms 预警窗口（预警期间动鼠标或打字即可取消）。**YOLO** 会立即执行并在屏幕边缘亮起红光。在单次输入借用、弹窗保持或键盘借用锁定期间，误触的键鼠输入会被丢弃，按 `⌃⌥⌘.` 可立刻解锁停止并切回询问模式（最长 8 秒自动超时解锁）。若 macOS 拒绝锁定输入或分离物理鼠标与光标，Agent Screen 会跳过该次操作并告知 agent 原因。

- **指针归位。** 若在 agent 使用你的鼠标期间拔掉原显示器，Agent Screen 会将指针及暂存的点击归位到剩余可用屏幕上最近的位置。

- **独立开关与钥匙串封签。** 设置中为用户物理屏幕和受保护的 app 提供独立启用开关。在签名发布版中，保存自主模式设置的 SQLite 数据库由你的登录钥匙串密钥封签保护，外部 shell 脚本无法擅自提权。

## 安装

1. **安装应用。** 需要 macOS 15 或更高版本。使用开头的 Homebrew 命令安装（`brew trust` 用于信任第三方 tap），或[下载经公证的 DMG](https://agentscreen.app/download)，打开后将 Agent Screen 拖入 `/Applications`。应用空闲时会通过 Sparkle 自动更新，直接升级到最新版本。也可以随时点“重启以更新”：Agent 显示器和其中的窗口都会保留，agent 接着用。如果在“设置（更新）”中切换到 **Nightly**，应用会在 `main` 变更后几小时内获取最新构建（正式版即由这些构建晋升）；切回 **Stable** 则会在下个正式版发布时回到稳定通道。

2. **授予权限。** 打开 Agent Screen，允许 **辅助功能（Accessibility）** 与 **录屏与系统录音（Screen & System Audio Recording）** 权限。

3. **连接客户端。** 在“设置 > Agent”里点击 **一键接入全部（Connect All Detected）**，或运行以下命令：

   ```sh
   "/Applications/Agent Screen.app/Contents/MacOS/AgentScreen" mcp install
   ```

   该命令会自动配置本机检测到的[受支持客户端](docs/clients.md)，包括 Claude Code、Codex、Cursor、Claude Desktop、Gemini CLI、OpenCode、VS Code、Zed、Kiro 和 LM Studio，并安装内置 skill。

4. **独立安装 skill（可选）。** 可直接跟踪 GitHub 上的最新版本：在 Claude Code 中运行 `claude plugin install agent-screen --marketplace Fanzzzd/agent-screen`，或运行 `npx skills add Fanzzzd/agent-screen -g`；也可以把 [docs/agents/AGENTS.md](docs/agents/AGENTS.md) 粘贴到自己的 `AGENTS.md` 或 `CLAUDE.md` 中。

**试一试。** 开启一个新会话，输入：“用 Agent Screen 在你自己的显示器上打开计算器，算出 12 × 34。”

## MCP 工具

| 分类 | 工具 | 用途 |
| --- | --- | --- |
| 显示器 | `create_display`、`use_display`、`end_display` | 创建最多 4 块显示器（返回 `preview_url`）、挂载物理屏或手机、结束显示器 |
| 窗口 | `launch_app`、`place_window`、`list_windows`、`set_disposition`、`window_access` | 启动 app、放置或调整窗口、声明轮用让出、窗口授权 |
| 画面与界面 | `computer`、`get_window_state`、`act_on_element`、`wait_for_change` | 显示器操作、带编号的辅助功能控件树、控件动作、等待变化 |
| 控制协作 | `request_help`、`wait_for_control`、`request_control`、`input_queue` | 发起求助、协调接手归还、查看待批准的输入队列 |
| 录制与诊断 | `record_display`、`get_diagnostics`、`report_issue` | 录制带音频的 MP4、读取构建诊断信息、生成脱敏问题报告草稿 |
| 记忆 | `app_notes` | 按 bundle id 读写单个 app 的操作笔记 |

每个会话只能操作自己的显示器。内置的 [skill](skills/agent-screen/SKILL.md) 会指导 agent 正确使用这些工具。

用于比较的控件树按连接和会话隔离，只在内存中短期保留，不缓存截图。应用笔记由同一实例的会话共享，保存在本地。

即使应用没有提供控件树，`computer` 也能直接按截图坐标操作。`act_on_element` 默认返回图片和变化的控件行。缺少可靠的比较基准或控件层级变化时，返回当前树。macOS 新检测到的菜单可能超出窗口，因此图片会显示整个显示器。`read_text` 保留排队中的点击和弹窗保持状态。传 `result: "state"` 可完整读取，`"changes"` 只看差异（弹出菜单时仍附图），`"none"` 跳过两者。搭配 `"none"` 传 `image: true` 可只取显示器截图，跳过读树。

焦点窗口移出 Agent 显示器后，键盘输入会暂停，直到 agent 重新选择窗口。如果窗口已关闭，按键仍可发送到该显示器上同一 app 的其他窗口。如果 macOS 把文稿作为新标签页打开在另一块显示器的现有窗口中，`launch_app` 会将窗口留在原处，并尝试只关闭新增的标签页。

## 已知限制

- **显示器镜像。** 如果 macOS 将新建的 Agent 显示器设为镜像，而 Agent Screen 无法核对已保存的显示器排列或无法保存镜像记录，就会释放这块新显示器。

- **依赖 macOS 私有 API。** 底层使用 SkyLight 与 `CGVirtualDisplay`，因此无法上架 Mac App Store，且未来的 macOS 版本可能需要适配补丁。

- **非安全沙盒。** agent 以你的 macOS 用户身份直接操作本机真实 app 和登录态。如果需要操作系统级隔离，请改用 UTM 或 Tart 等虚拟机。

- **复制、粘贴与撤销。** macOS 上没有键盘焦点的窗口不会响应 `⌘C`、`⌘V` 和 `⌘Z`，因此它们在 Agent 显示器里无效；`⌘A` 仍可全选。后台没有撤销快捷键，支持控件读写的输入框会由 agent 通过 `act_on_element`（`read_text`、`insert_text`）完成读写。

- **输入与窗口。** 对非活跃窗口的第一次点击只会激活该窗口。会过滤定向进程事件的纯画布 app 和游戏可能忽略后台输入。已在运行的 app 新弹出的窗口会在你的屏幕上闪现约 30 ms 后被移走（测试中最长约 140 ms）。锁屏期间输入与截屏均会被系统拦截。

- **agent 打开菜单时你正在打字。** macOS 可能会把你的按键路由到另一块显示器上打开的菜单里。Agent Screen 会在关闭该菜单期间短暂暂存你的按键；若该 app 长时间无响应，暂存的按键可能会被丢弃，以防误触菜单命令。

- **悬停。** 在 Agent 显示器上，`mouse_move` 可以通过 DevTools 连接触发网页悬停效果；移出网页到工具栏或其他窗口时不会向原网页发送离开事件。未连接的网页、AppKit 跟踪区域和原生工具提示（包括 HTML `title` 提示）可能只响应系统指针。此操作不会移动你的指针。

- **焦点切换。** 如果 agent 操作的 app 自行切到前台，Agent Screen 会拦截落在该 app 新窗口上的误点。只有确认焦点回到你的窗口后，才会发送暂存的按键。

- **右键菜单。** 如果 Agent 显示器上的后台右键点击失败，自动和 YOLO 模式可以改用你的指针重试，并在空闲时让该 app 保持在前台 5 秒（打字时最长 8 秒），供 agent 选择菜单项。红光亮起期间，你的键鼠输入会被锁定并丢弃（最长 8 秒超时自动解锁），避免误点关闭菜单；随时按 `⌃⌥⌘.` 可立即解锁并停止。手动允许不会让菜单保持打开，所以在询问模式下 Agent Screen 会拒绝这种重试。

- **指针操作被拦截。** Agent Screen 拦截点击、拖拽或菜单选择时，会告诉 agent 哪项检查未通过。如果弹窗在截屏前已关闭，Agent Screen 仍会拒绝瞄准该弹窗的真实点击，以免点到下方的窗口。如果同一 app 的另一个窗口挡住了点击位置，Agent Screen 会提醒 agent 先关掉弹窗，查看新截图后再试。

- **拖拽与共享浏览器。** 跨窗口拖拽以及不受支持的网页拖拽会进入输入队列等待批准。如果你正在非 Chrome 浏览器里打字，冲突的后台点击和按键会延后到你切走后再发。

- **调度中心、窗口管理器与异常修复。** 关闭“显示器具有单独的空间”后，切换桌面会把 agent 窗口带到当前空间。如果使用平铺窗口管理器，建议优先使用 [AeroSpace](docs/aerospace.md)，或等待 [OmniWM](docs/omniwm.md) 官方支持（yabai 尚未测试）。OmniWM 官方版尚不支持 External Claims。由于 OmniWM 维护者在 [OmniNull/OmniWM#1603](https://github.com/OmniNull/OmniWM/pull/1603#issuecomment-7935680097) 中指出该 PR 存在若干问题（包含一处“可能致命的崩溃”，原文“possibly critical crash”）并计划由其自行完成上游实现，我们已暂停推荐基于同一提交构建的临时 fork 预览版（`v0.9.6-agent-screen-preview.1`）。详情与回退到官方版的步骤见 [docs/omniwm.md](docs/omniwm.md)。显示器变动后若出现卡顿，可运行 `AgentScreen colorsync setup` 修复。更新后若遇权限报错，可运行 `AgentScreen permissions reset` 重置权限。

## 隐私

- 无遥测。应用运行在你的 Mac 本机，Sparkle 会在启动时及每 4 小时检查一次 GitHub 更新。已下载的更新等待安装期间，Agent Screen 每 4 小时读取一次同一更新源，安装前会再读取一次。通过 USB 连接 iOS 或 iPadOS 27 及以上设备时，Agent Screen 优先复用设备已挂载的兼容开发者磁盘映像。需要挂载时，应用会先检查本机的 Xcode 映像（构建号 `27B52` 及以上）和缓存。应用仅从 GitHub（`raw.githubusercontent.com`）或 jsDelivr（`cdn.jsdelivr.net`）自动下载缺失或损坏的文件。完整映像约 18 MB，已通过 SHA-384 校验的文件可在重试时复用。每次挂载都会将设备的芯片标识（含唯一 ECID）和一次性随机数发送给 Apple 签名服务（`gs.apple.com`），为该设备个性化映像。

- Agent Screen 将录屏和系统录音保存在你的 Mac 上。MCP 客户端与 Agent Screen 通信使用的本地 socket 仅限你当前的用户账号打开。

- `get_window_state` 会将辅助功能文本返回给 MCP 客户端，默认还会附上可用的窗口截图。根据客户端的配置，这些工具结果可能会发送给模型提供商。

- `report_issue` 会自动剔除已知的隐私信息模式，且会先等你审阅草稿，未经你确认绝不会在 GitHub 打开任何页面。

## 平台与路线图

- **macOS（现已可用）。** 通过 Homebrew 或经公证的 DMG 安装，详见[安装](#安装)。

- **Linux（Beta）。** 安装[桌面入口](docs/linux.md#add-agent-screen-to-the-applications-menu)后，可从应用菜单打开 Agent Screen。每个 agent 使用独立的无头 Wayland 合成器（`sway`）以及隔离的 D-Bus/AT-SPI2 总线、网页预览、Peek 实时缩略图和可直接接手操作的 Viewer，支持 GNOME、KDE、Sway、Hyprland 与 X11。安装步骤、架构说明与 Beta 限制见 [docs/linux.md](docs/linux.md)。

- **[Windows（Beta）](docs/windows-beta.md)。** 在开始菜单添加 Agent Screen 快捷方式，或从托盘打开 Peek，选择缩略图进入 Viewer。用“交给”和“取回”在桌面与 Agent 显示器之间移动窗口。画面只读，点击“暂停输入”可暂停 Agent 的操作。

## 文档与开发

[CONTEXT.md](CONTEXT.md)（领域概念） · [ARCHITECTURE.md](ARCHITECTURE.md)（架构与取舍） · [docs/clients.md](docs/clients.md)（MCP 客户端） · [docs/linux.md](docs/linux.md)（Linux Beta） · [docs/aerospace.md](docs/aerospace.md)（AeroSpace） · [docs/omniwm.md](docs/omniwm.md)（OmniWM） · [docs/REPORTING_BUGS.md](docs/REPORTING_BUGS.md)（问题排查） · [CHANGELOG.md](CHANGELOG.md)（更新日志） · [llms.txt](https://agentscreen.app/llms.txt) / [llms-full.txt](https://agentscreen.app/llms-full.txt)（LLM 参考）

如需从源码构建，请先安装 Rust，然后运行 `apps/macos/scripts/install.sh`。如需单独安装或升级 Agent Screen Dev，请运行 `apps/macos/scripts/install.sh debug`。详见 [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) 与 [CONTRIBUTING.md](CONTRIBUTING.md)。

本项目采用 MIT 协议开源（[LICENSE](LICENSE)）。后台输入方案移植自 [trycua/cua](https://github.com/trycua/cua)（MIT）。Android 串流内置了未修改的 `scrcpy-server`（Apache 2.0）。完整声明见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
