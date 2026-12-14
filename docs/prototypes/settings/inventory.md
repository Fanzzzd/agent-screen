# Settings window inventory (current, af5891cd)

Source: `apps/macos/src/ui/setup.rs`, `apps/macos/src/ui/theme.rs`, `apps/macos/src/mac/permissions.rs`, `crates/model/src/wallpaper.rs`. Restoration: `current.html` in this folder. Sizes are points (CSS px at 1x).

"Ready" means `status.complete() && !restart`: both permissions granted and Screen Recording does not need a reopen. "Setup" means not ready (first launch).

## Window

| Property | Value |
|---|---|
| Width | 520 |
| Height | opens at 640, then fits content + footer, max 760; content scrolls past that, footer pinned |
| Background | `theme.card` |
| Content padding | x 32, top 36 (ready) or 44 (setup), bottom 6 |
| Footer | x 32, top 12, bottom 20, gap 12; note 11 secondary (wraps), then the close button |
| Scroll bar | none drawn |
| Keys | Tab / Shift-Tab move between buttons, Return or Space press, Escape closes; focus ring = 2 pt accent spread shadow |
| Traffic lights | close only; minimize and zoom disabled (grey) |

Order top to bottom: Move to Applications banner (only from a temporary location), header, Permissions, Autonomy, Agents, Agent Displays, Updates (ready only), footer.

## Header

| State | Layout | Copy (en / zh) |
|---|---|---|
| Ready | row, gap 14, centered vertically; icon 52; title 17 bold; status 12 secondary, gap 3 | title "Agent Screen" |
| Ready, an agent loaded the tools | | "{agent} loaded Agent Screen's tools. Ask your agent to create a display: its apps run there, off your screen." / "{agent} 已加载 Agent Screen 的工具。让 agent 创建显示器，它的 app 将在其中运行，不占用你的屏幕。" |
| Ready, a client config runs this copy, none loaded | | "Start a new agent session and ask it to create a display. Its apps run there, off your screen." / "新建一个 agent 会话，让它创建显示器。它的 app 将在其中运行，不占用你的屏幕。" |
| Ready, nothing configured | | "Connect your agent below, then ask it to create a display." / "先在下方接入 agent，再让它创建显示器。" |
| Setup | column, centered, gap 6; icon 64 + mb 6; title 19 bold; body 12.5 secondary centered, max width 380 | "Get Agent Screen working" / "让 Agent Screen 开始工作"; "Agents use apps on a display beside yours. Agent Screen needs to see that display and to click and type for the agent." / "Agent 在独立的显示器上操作 app。Agent Screen 需要读取该显示器的画面，并代 agent 点击和输入。" |

## Move to Applications banner (any state, only when run from a temporary place)

Container: mb 18, radius 12, bg orange 12%, 1 pt border orange 35%; a `stacked` row inside, badge alert/orange.

- Title: "Move to Applications First" / "请先移至“应用程序”".
- Detail by place: disk image "Running from the disk image: permissions and agents set up here break once it moves" / "当前从磁盘映像运行，移动后此处设置的权限和 agent 会失效"; Downloads "Running from Downloads: permissions and agents set up here break once it moves" / "当前从“下载”运行，移动后此处设置的权限和 agent 会失效"; translocated "macOS runs a temporary copy: permissions and agents set up here won't last" / "macOS 正在运行临时副本，此处设置的权限和 agent 不会保留".
- Steps: Idle: orange button "Move to Applications…" / "移至应用程序…". Copying: busy "Copying…" / "正在拷贝…". AskReplace: note (label color) "Replace the Agent Screen in Applications?" / "替换“应用程序”中的 Agent Screen？", buttons "Cancel" / "取消" + orange "Replace" / "替换". Failed: orange note "Didn't work: {error}. Drag it to Applications in Finder instead." / "未成功：{error}。请在访达中将它拖到“应用程序”。", orange button "Try Again" / "重试".

## Section: Permissions / 权限

Trailing link: "Reset Permissions…" / "重置权限…" (opens the reset confirm). Shown in every state.

| # | Row | Title | Detail | States and action | Shown |
|---|---|---|---|---|---|
| 0 | Reset confirm (stacked, row bg orange 8%) | "Reset Agent Screen's Permissions?" / "重置 Agent Screen 的权限？" | "Clears only its Screen Recording, Accessibility and Input Monitoring entries, ends open Agent Displays, then reopens Settings" / "仅清除它的录屏、辅助功能和输入监控条目，结束已打开的 Agent 显示器，然后重新打开设置" | Confirm: "Cancel" / "取消" + orange "Reset & Reopen" / "重置并重启". Failed: same plus orange note "Didn't work: {error}" / "未成功：{error}" | only after Reset Permissions… |
| 1 | Screen Recording, badge display | "Screen & System Audio Recording" / "录屏与系统录音" | "Show agent displays and take screenshots" / "显示 Agent 显示器的画面并截图" | see permission states below | always |
| 2 | Accessibility, badge pointer | "Accessibility" / "辅助功能" | "Click, type and place windows for agents" / "代 agent 点击、输入和摆放窗口" | see permission states below | always |
| 3 | Notifications, badge bell | "Notifications" / "通知" | "When an agent needs your help or is done" / "Agent 需要协助或结束使用显示器时提醒你"; denied: "Off in System Settings. Turn on Allow Notifications for Agent Screen." / "已在系统设置中关闭。请开启 Agent Screen 的“允许通知”。" | Allowed: done "On" / "已开启", green badge. Not asked: "Allow…" / "允许…" (accent only when permissions complete). Denied: "Open Settings…" / "打开设置…". Unknown: nothing | always |

Permission states (rows 1 and 2):

| State | Action | Note | Badge |
|---|---|---|---|
| Off, first missing | accent "Turn On…" / "开启…" | none | accent |
| Off, not first | plain "Turn On…" / "开启…" | none | accent |
| Waiting (sent to System Settings) | plain "Open Settings Again" / "重新打开设置" | secondary "Turn on Agent Screen in System Settings. This row updates by itself." / "在系统设置中打开 Agent Screen 的开关，此处会自动更新" | accent |
| Still off after waiting | accent "Reset & Reopen…" / "重置并重启…" | orange "Already on? Reset clears the old entry" / "已开启仍无效？重置可清除旧条目", plus link "Open Settings Again" / "重新打开设置" under it | accent |
| Granted | done "On" / "已开启" | none | green |
| Screen Recording granted, needs reopen (makes the window not ready) | accent "Reopen Agent Screen" / "重新打开 Agent Screen" | orange "Takes effect once Agent Screen reopens" / "重新打开 Agent Screen 后生效" | green |

## Section: Autonomy / 自主模式 (every state)

| # | Row | Content | States and action |
|---|---|---|---|
| 1 | Autonomy mode (custom layout: px 14, py 12, column gap 6) | Segments "Ask" / "询问", "Auto" / "自动", "YOLO"; link "Show the Red Glow" / "预览红光" at right; mode line under | Ask line: "Agents ask before they take a window, your mouse or your keyboard." / "agent 取用窗口、鼠标或键盘前先询问". Auto: "Agents take windows you aren’t using and use your mouse and keyboard while they rest. Touch either to stop." / "agent 取用你没在用的窗口，在鼠标和键盘空闲时使用，一碰即停". YOLO: "Agents take windows, your mouse and your keyboard at once, even while you use them. ⌃⌥⌘. stops them." / "agent 立即占用窗口、鼠标和键盘，你正在用也不等；按 ⌃⌥⌘. 停止". Chosen segment accent 90%, YOLO red 90% |
| 1a | YOLO ended line (11, secondary) | when YOLO ended by itself and mode is not YOLO | "YOLO turned off when your Mac locked." / "Mac 锁定后 YOLO 已关闭"; "…when your Mac slept." / "Mac 睡眠后 YOLO 已关闭"; "…when you switched users." / "切换用户后 YOLO 已关闭"; "…when Agent Screen restarted." / "Agent Screen 重启后 YOLO 已关闭"; Stop by the user: no line |
| 1b | Glow caption (11, red) | after Show the Red Glow | "This glow means an agent has your mouse or keyboard." / "出现红光表示 agent 正在用你的鼠标或键盘" |
| 1c | YOLO confirm (mt 4, p 12, radius 10, bg red 8%, gap 4) | after choosing YOLO from another mode | title 13 semibold "Turn on YOLO?" / "开启 YOLO？"; body 11.5 secondary "Agents won’t wait for you. Password fields, system prompts and protected apps stay out. YOLO turns off when your Mac locks or sleeps." / "agent 不再等你。密码框、系统提示和受保护的 app 除外。Mac 锁定或睡眠后 YOLO 自动关闭"; buttons (mt 6, gap 8, right) "Cancel" / "取消" + red "Turn On YOLO" / "开启 YOLO" |
| 2 | Allow agents on your screens, badge display | "Allow agents on your screens" / "允许 agent 使用你的屏幕" | Off: "Off. Agents only operate on private virtual Agent Displays" / "已关闭。Agent 仅使用独立的虚拟 Agent 显示器", button "Turn On" / "开启", badge secondary. On: "Agents can use your main and external displays via use_display under Autonomy Mode" / "Agent 可在自主模式约束下通过 use_display 使用你的主屏与副屏", "Turn Off" / "关闭", badge accent |
| 3 | No restrictions, badge alert | "No restrictions" / "不拦截任何弹窗与 app" | Off: "Off. Protected apps, macOS prompts, password fields and kept windows stay with you" / "已关闭。受保护的 app、系统弹窗、密码框和保留窗口仍归你", "Turn On…" / "开启…", badge secondary. On: "On. Agent Screen doesn’t stop agents at protected apps, macOS prompts, password fields or kept windows. Stays on until you turn it off" / "已开启。Agent Screen 不再拦截受保护的 app、系统弹窗、密码框和保留窗口。你关闭前一直开启", "Turn Off" / "关闭" (applies at once), badge orange |
| 3a | No restrictions confirm (mx 14, mb 12, p 12, radius 10, bg orange 8%) | after Turn On… | "Turn on No restrictions?" / "开启「不拦截任何弹窗与 app」？"; "Agents may then use System Settings, password managers and other protected apps, click macOS prompts, type into password fields and Secure Input, and take kept windows. Ask mode and a locked screen still stop them. This is dangerous, and it stays on until you turn it off." / "agent 将可以使用系统设置、密码管理器等受保护的 app，点击系统弹窗，在密码框和安全输入中输入，并取用保留窗口。询问模式和锁屏仍会拦住它们。此项有风险，开启后一直有效，直到你关闭"; "Cancel" / "取消" + orange "Turn On" / "开启" |

## Section: Agents / Agent (every state)

| # | Row | Title | Detail | States and action | Shown |
|---|---|---|---|---|---|
| 1 | MCP Clients, badge plus | "MCP Clients" / "MCP 客户端" | loaded: "{agent} loaded the tools" / "{agent} 已加载工具"; probing: "Looking for agent clients…" / "正在查找 agent 客户端…"; none found: "No agent client found. Use Other MCP Clients below" / "未找到 agent 客户端，请使用下方的其他客户端"; earlier load: "{client} last loaded the tools on {day}" / "{client} 上次于 {day}加载工具"; else "{n} found on this Mac" / "在这台 Mac 上找到 {n} 个" | pending (not connected + old path) > 0: "Connect All Detected ({n})" / "一键接入全部 ({n})", accent only when permissions complete. Running all: busy "Connecting…" / "正在接入…". Loaded, nothing pending: done "Connected" / "已接入", green badge. Else nothing | always |
| 2 | Client list, one row per client | name 12.5 semibold, 7 pt dot, state 11 in the dot color | optional error line 11 orange, indented 13 | see client states below | when the probe found clients |
| 3 | Other MCP Clients, badge tray (secondary) | "Other MCP Clients" / "其他客户端" | "Copy the server's config in the format your client takes" / "按客户端的格式复制服务器配置" | links (gap 12, wrap, mt 2): "JSON", "OpenCode", "TOML", "Command" / "命令", "Client Guide" / "客户端说明"; a copy link reads "Copied" / "已复制" after a click; no right action | always |
| 4 | Test prompt, badge play | "Use Agent Screen to open Calculator and compute 12 × 34" / "用 Agent Screen 打开计算器算 12 × 34" | waiting: "Paste it into a new agent session" / "粘贴到新的 agent 会话中"; done: "{agent} is using Agent Screen" / "{agent} 已在使用 Agent Screen" | waiting: accent "Copy" / "复制", then plain "Copied" / "已复制". Done: done "Working" / "已生效", green badge | ready, a client configured, no agent ever loaded the tools; stays (green) for the run once shown |
| 5 | Bug Reports, badge alert | "Bug Reports" / "问题报告" | on: "Agents' reports wait on a card for your review" / "Agent 的报告先显示在卡片上供你审阅"; off: "Off. Agents only show you their report" / "已关闭。Agent 仅向你展示报告" | "Turn Off" / "关闭" or "Turn On" / "开启"; badge green when on, secondary off | always |

Client states (`Pill`), from `preview_rows("setup-agents-mixed")`: Claude Code Live, Codex Configured, Claude Desktop Configured (restart client), Cursor Stale, Zed Invalid (error "settings.json was left as it is: expected a value at line 4"), Gemini CLI and OpenCode Not connected. `preview_rows` for any other surface: Claude Code and Codex Configured.

| Pill | Label (en / zh) | Color | Button (small) |
|---|---|---|---|
| Live | "Live now" / "已实时连入" | green | "Disconnect" / "断开" |
| Configured | "Configured · new sessions pick it up" / "已配置，新开会话生效" | green | "Disconnect" / "断开" |
| Configured, restart client | "Configured · restart the app" / "已配置，重启后生效" | green | "Disconnect" / "断开" |
| Stale | "Old path" / "路径已过期" | orange | orange "Fix Path" / "修复路径" |
| Not connected | "Not connected" / "未接入" | secondary | "Connect" / "接入" |
| Invalid | "Config can't be read" / "配置格式有误" | red | "Show File" / "显示文件" |
| Busy (its own action, or Connect All for pending rows) | | | busy "Working…" / "正在处理…" |

## Section: Agent Displays / Agent 显示器

| # | Row | Title | Detail | States and action | Shown |
|---|---|---|---|---|---|
| 1 | Smooth Display Changes, badge display | "Smooth Display Changes" / "流畅切换显示器" | missing: "Prevents stutter. Needs admin password once" / "防止卡顿。需输入一次管理员密码"; on: "Keeps many displays from making your Mac stutter" / "多块显示器时保持系统流畅"; error: "Didn't work: {error}" / "未成功：{error}" | missing "Install…" / "安装…"; outdated "Update…" / "更新…"; busy "Waiting for your password…" / "等待输入密码…"; on: done "On" / "已开启", green | always |
| 2 | Wallpaper, badge image | "Wallpaper" / "壁纸" | default "Names each display. Not in screenshots" / "标出每块显示器，截图中不含"; built-in "Built-in picture. Not in screenshots" / "内置图片，截图中不含"; custom "Your picture. Not in screenshots" / "你选的图片，截图中不含" | "Choose…" / "选择…"; tiles under the row: "Default" / "默认", "Indigo" / "靛蓝", "Paper" / "素纸", "Mist" / "雾蓝", "Amber" / "暖杏", "Sky" / "彩霞", plus "Yours" / "自选" once the user chose a picture; click selects | ready |
| 3 | Side of Your Screens, badge display (orange when warning) | "Side of Your Screens" / "放在屏幕哪一侧" | Auto, link known: "Auto: {side}, away from the Mac linked on the {peer}" / "自动：{side}，避开{peer}链接的 Mac"; Auto: "Auto: {side}, until a Mac is linked on one side" / "自动：{side}，有 Mac 链接在某一侧时自动避开"; manual against a link (warns): "A Mac is linked on the {peer}. Choose Auto to keep that edge free" / "{peer}链接了一台 Mac。选“自动”可空出这条边"; manual: "Displays in use move when they end" / "使用中的显示器结束后再移过去". Side names "left"/"right" / "左侧"/"右侧" | segments "Auto" / "自动", "Left" / "左侧", "Right" / "右侧" (segment px 12) | ready |
| 4 | Your Screens, badge display | "Your Screens" / "你的屏幕" | "Where Universal Control links another Mac" / "通用控制把另一台 Mac 链接在哪里" | "Show…" / "查看…" opens the Displays window | ready |
| 5 | AeroSpace, badge tiles | "Keep AeroSpace Off Agent Displays" / "让 AeroSpace 忽略 Agent 显示器" | ignoring: "Leaves Agent Screen's displays alone" / "忽略 Agent Screen 的显示器"; else "Otherwise it puts your workspaces on agents' displays" / "否则会把你的工作区放到 agent 的显示器上" | ignoring: done "On" / "已开启", green; not set up: "Set Up…" / "配置…", accent badge; pinned: "Open Config…" / "打开配置…", orange badge, orange note "Workspace {list} is pinned to a monitor number an agent uses" / "工作区 {list} 固定的显示器编号已被 agent 占用" | ready, AeroSpace running or a workspace pinned |
| 6 | Separate Spaces, badge display orange | "Displays Have Separate Spaces" / "显示器具有单独的空间" | "Off: switching desktops moves agents' windows away" / "已关闭：切换桌面会移走 agent 的窗口"; orange note "Turn it on in Desktop & Dock > Mission Control, then log out" / "请在“桌面与程序坞 > 调度中心”中打开，然后注销" | "Open Settings…" / "打开设置…" | ready, and the setting is off |
| 7 | Transit, badge display | "Returned Windows Wait in Transit" / "归还的窗口先放中转区" | "Click the app in the Dock to get its window." / "点 Dock 里的 app 即可取回窗口。"; orange note "Experimental" / "实验性" | "Turn On" / "开启" or "Turn Off" / "关闭"; badge green on, secondary off | ready |

## Section: Updates / 更新 (ready only)

| Row | Title | Detail | Action |
|---|---|---|---|
| Update Channel, badge check | "Update Channel" / "更新渠道" | Stable "Releases only." / "仅正式发布的版本。"; Nightly "Builds of main a few hours after each change. Releases come from these." / "main 每次改动后几小时内的构建，正式版从中晋级。"; note (secondary) "Version {v}" / "版本 {v}" (nightly adds the short commit) | segments "Stable" / "稳定版", "Nightly" / "每日构建" |

## Footer

- Note: "Used only on this Mac. Turn off anytime in System Settings." / "权限仅在本机使用，可随时在系统设置中关闭。"
- Button: ready "Done" / "完成", setup "Later" / "稍后". Accent when ready and an agent loaded the tools or a client is configured; plain otherwise.

## Tokens

### Type (GPUI system font; CJK falls back to PingFang SC)

GPUI line height is phi (1.618) x size; measured against the 2x screenshots it snaps to 0.5 pt.

| Use | Size | Weight | Line height | Color |
|---|---|---|---|---|
| Header title, ready | 17 | bold 700 | 27.5 | label |
| Header title, setup | 19 | bold 700 | 30.5 | label |
| Header status, ready | 12 | 400 | 19.5 | secondary |
| Header body, setup | 12.5 | 400, centered | 20 | secondary |
| Section title | 11.5 | semibold 600 | 18.5 | secondary |
| Row title / confirm title | 13 | 600 | 21 | label |
| Row detail / mode line / confirm body | 11.5 | 400 | 18.5 | secondary |
| Row note / glow caption / YOLO ended | 11 | 400 | 18 | per row (secondary, orange, red, label) |
| Link | 11.5 | medium 500 | 18.5 | accent; hover 75%, press 60% opacity |
| Button | 12 | 600 | | label or white |
| Small button / segment | 11.5 | 600 | | label or white |
| Done state ("On") | 12 | 600 | 19.5 | green, check icon 14, gap 5 |
| Busy state | 12 | 400 | 19.5 | secondary |
| Client name | 12.5 | 600 | 20 | label |
| Client state / error | 11 | 400 | 18 | pill color / orange |
| Wallpaper tile label | 10.5 | 400, chosen 600 | 17 | secondary, chosen label |
| Footer note | 11 | 400 | 18 | secondary |

### Spacing and shape

| Element | Values |
|---|---|
| Section | mt 16; title px 4, pb 5; group radius 12, bg `control`; rows split by 1 pt `card_border` (not `hairline`) |
| Row (`item`) | px 14, py 10, gap 12, items centered; text column gap 2 |
| Stacked row | same padding, items top-aligned; actions row mt 6, right-aligned, gap 8 |
| Badge | 34 x 34, radius 9, tint = color at 16% (18% when on), icon 18 |
| Button (`button_base`) | h 28, px 14, pill; plain bg `control`, hover `control_hover`; prominent bg color 90%, hover 100%, white text; press 70% opacity |
| Small button | h 24, px 11, pill; plain bg `control_hover` x 0.6 |
| Segmented | track bg `card`, p 2, gap 2, pill; segment h 24, px 14 (park: 12); chosen accent 90% (YOLO red 90%), white; others label, hover `control_hover` |
| Autonomy row | px 14, py 12, column gap 6 |
| Confirm boxes | p 12, radius 10, gap 4; YOLO mt 4, bg red 8%; No restrictions mx 14, mb 12, bg orange 8% |
| Reset row | bg orange 8% across the full row; the group has no clipping, so the tint keeps square corners at the group's rounded top |
| Client row | pl 60 (lines up with row text), pr 14, py 7, gap 10; inner gap 1; name line gap 6; dot 7 |
| Wallpaper tiles | row px 14, pb 12, gap 6; tile flex 1, gap 4; picture h 36, radius 6, 2 pt border (`accent` chosen, `card_border` else); Default tile = rgb(69,61,111) with bars 24x4 (white 95%) and 32x2 (white 60%), gap 3 |
| Location banner | mb 18, radius 12, bg orange 12%, 1 pt border orange 35% |
| Header | ready: gap 14, icon 52; setup: gap 6, icon 64 + mb 6 |

### Colors (`theme::palette`)

| Token | Dark | Light |
|---|---|---|
| card | #1e1e20 | #f6f6f8 |
| card_border | #ffffff26 | #0000001f |
| hairline (unused here) | #ffffff14 | #00000012 |
| label | #f5f5f7 | #1d1d1f |
| secondary | #98989d | #6e6e73 |
| control | #ffffff1f | #0000000f |
| control_hover | #ffffff33 | #0000001f |
| accent (follows the system accent when set) | #0a84ff | #007aff |
| orange | #ff9f0a | #ff9500 |
| red | #ff453a | #ff3b30 |
| green (`setup::green`, both) | #30d158 | #30d158 |

### Icons (`apps/macos/assets/icons`)

display (Screen Recording, Smooth Display Changes, Side, Your Screens, Separate Spaces, Transit, Allow agents on your screens), pointer (Accessibility), bell (Notifications), alert (No restrictions, Bug Reports, Reset, banner), plus (MCP Clients), tray (Other MCP Clients), play (Test prompt), image (Wallpaper), tiles (AeroSpace), check (Update Channel, done state).

## Observations for the redesign (facts from the code)

- The window has 19 row slots (the client list counted as one), plus the reset row, 2 confirm boxes and the banner; 8 slots appear only when ready (test prompt, the 6 display rows after Smooth Display Changes, Update Channel).
- Four rows use the same display badge in accent and sit next to each other in Agent Displays (Smooth Display Changes, Side, Your Screens), so the icons do not tell them apart.
- Bug Reports sits in Agents and reuses the alert icon of No restrictions.
- Green "On" rows have no action; the only way back is System Settings, named in the footer.
- Button labels mix verbs per row: "Turn On", "Turn On…", "Install…", "Set Up…", "Show…", "Choose…".
- The English row titles mix Title Case ("Smooth Display Changes") and sentence case ("Allow agents on your screens", "No restrictions").
