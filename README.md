<div align="center">

# HiScreen

**Rust + Tauri 2 + Vue 3 打造的局域网屏幕分享工具**

[简体中文](README.md) | [English](README_EN.md)

主机选择任意屏幕开始分享 · 观众用浏览器扫码即看 · 系统声音 / 麦克风同步 · 在线文字群聊 · 自适应画质 · 观众管理 · 连接密码保护 · 跨平台（Windows / macOS / Linux）

![Rust](https://img.shields.io/badge/Rust-stable-DEA584?logo=rust&logoColor=white)
![Tauri](https://img.shields.io/badge/2.x-24C8D8?logo=tauri&logoColor=white)
![Vue](https://img.shields.io/badge/Vue-3.x-4FC08D?logo=vue.js&logoColor=white)
![TypeScript](https://img.shields.io/badge/TypeScript-5.x-3178C6?logo=typescript&logoColor=white)
![Vite](https://img.shields.io/badge/Vite-7.x-646CFF?logo=vite&logoColor=white)
![Naive UI](https://img.shields.io/badge/Naive_UI-2.x-18A058)

</div>

<div align="center">

## 界面预览

**主机端**（选择显示器 · 实时预览 · 地址 / 二维码）

![主机端界面](docs/screenshots/HiScreen-1.png)

**观众端**（浏览器打开 `https://主机IP:7870` 即看，无需安装客户端；首次访问点「高级 → 继续前往」跳过自签证书提示）

![观众端界面](docs/screenshots/HiScreen-2.png)

</div>

---

## 简介

HiScreen 是一款局域网屏幕分享软件：主机运行本程序，选择要分享的显示器并点击「开始分享」，同一局域网内的任何设备（手机 / 平板 / 电脑）用浏览器访问 `https://主机IP:7870` 即可实时观看画面与收听声音（系统声音 / 麦克风），无需安装任何客户端（服务使用自签 HTTPS 证书，首次访问点「高级 → 继续前往」即可）。

## ✨ 功能特性

**屏幕分享**

- 🖥️ **多显示器选择**：枚举所有物理显示器（分辨率 / 主显示器标记），选择任意一块开始分享，分享中可实时切换
- 🌐 **浏览器观看**：观众页零依赖（HTTPS + WebSocket 自包含页面），视频 JPEG 帧流 + 音频 PCM 流，自动重连
- 🎚️ **自适应画质（ABR）**：服务端内置 5 档画质阶梯（帧率 / JPEG 质量 / 分辨率上限），按观感代价排序降级——先降 JPEG 质量、再温和降帧率、最后才降分辨率；根据观众实际到达率与绘制情况自动升降档（带迟滞防抖动），换档实时生效并广播到观众页，无需重启分享
- 🎬 **双编码模式**：「视频与质量」页可选 **JPEG**（脏区块管线，任何浏览器可看）或 **H.264**（OpenH264 软编 + 观众端 WebCodecs 硬解，同带宽画质更高）；编码模式为会话级选择，**每次启动默认 H.264**；切换即时生效并通知所有观众端原地换管线，静态桌面两种模式都零流量。H.264 需观众浏览器支持 WebCodecs（Chrome / Edge 102+、Firefox 130+），不支持时观众页显示醒目提示
- 🔊 **系统声音分享**：Windows 通过 WASAPI loopback 采集系统声音；macOS / Linux 优先取 PulseAudio/PipeWire monitor 源（否则麦克风）
- 🎙️ **麦克风语音分享**：「视频与质量」页开启麦克风（默认关闭、会话级开关，每次启动都不开启），可选设备（下拉 + 刷新按钮）、调节音量（0–200%），绿→黄→红渐变实时电平条试音；开启后与系统声音自动混音推流
- 🎛️ **画质可调**：视频质量（JPEG 质量 10–100%）与目标帧率（10–60 FPS）实时生效，无需重启分享
- 🖱️ **鼠标光标分享**：可开关的鼠标光标叠加（Windows 采集时合成进视频帧，观众可见光标移动）
- 🖼️ **主机预览**：每 2 秒同步一次，仅在窗口处于前台时更新（最小化 / 切到其它窗口自动暂停，切回自动恢复）；分享中预览同样实时刷新（缩略图由推流会话直接产出，不与采集冲突）
- 📱 **扫码即看**：主机 UI 内嵌二维码，手机扫码直达观众页

**在线文字群聊**

- 💬 **双向群聊**：主机端聊天面板与观众网页端聊天框共用同一条消息流，消息格式「xxx 说：msg」；观众连接成功自动广播「欢迎 xxx 进入当前会议！」
- 📌 **悬浮聊天窗**：主机一键把应用窗口缩为 250×350 半透明置顶聊天小窗（屏幕右上角、标题栏可拖拽移动），取消悬浮自动恢复原窗口大小与位置；聊天照常收发，两处界面共用实时列表
- 😊 **表情输入**：主机端与观众端消息框前均有表情按钮，点击弹出表情列表，选一个表情插入输入框后弹窗自动收起
- 🎨 **身份配色**：主机发言者显示为「主讲人」并以琥珀色高亮，观众保持主题蓝色，一眼区分身份；系统消息居中灰字
- 🏷️ **观众昵称**：观众可在网页端设置昵称（回车或失焦才正式生效，输入过程中不生效），观众列表新增昵称列；首次设置广播「IP 用户设置昵称为 xxx」，修改昵称广播「xxx (IP) 用户昵称改为 xxx」

**观众端体验**

- 📐 **显示区恒定**：观众页显示区永远按主机显示器分辨率锁定布局，网速差时降低分辨率等比放大，只降清晰度、不跳动大小
- 🐢 **慢网提示**：由服务端 ABR 档位直接驱动，网速差时观众页顶部弹出蓝色横幅「当前网速较差，已自动降低画质」，让用户及时了解画质下降原因
- ⛔ **断连提示**：服务端突然断开时，已连接的观众页顶部显示红色横幅（图标 + 文字），实时显示区同步变灰变暗；重连成功自动恢复
- 🔆 **保持唤醒**：观众页处于前台时保持设备唤醒（Wake Lock API——HTTPS 分发使其普遍可用，不支持的浏览器自动退化为静默视频兜底，失败自动重试）；切到其它标签页取消保持，切回自动恢复，避免观看中途设备息屏
- 🔄 **画面旋转**：观众可 90° 步进旋转画面（旋转后自适应缩放铺满），方便竖屏场景观看
- ✨ **锐利 / 平滑切换**：观众可一键切换放大插值方式——平滑插值观感干净，最近邻锐利在接近整数倍放大时小字更清晰（选择持久保存）

**观众管理**

- 👥 **实时观众列表**：昵称 / 设备系统 / 浏览器 / 延迟（RTT）/ 已连接时长 / 音频开关状态；点击「IP 地址」列头可按 IP 升序 / 降序排序（按数值比较，再点一次恢复加入顺序）
- 📢 **广播通知**：主机发送文字通知，所有观众页弹横幅提示，可指定停留时长（5 秒 ~ 60 分钟）
- 📊 **声音电平条**：观众页收到声音时显示绿→黄→红渐变 dB 电平条（数值同步显示），可一键开关显示
- ⛔ **断开观众**：单独踢除任意观众连接，该 IP 10 分钟内无法重连（观众页显示剩余等待时间，到期自动恢复）

**网络与运维**

- 🛡️ **HTTPS 分发**：观众页与 WebSocket 全程 TLS 加密（默认使用覆盖局域网 IP 的自签证书：首次启动生成后保存在应用数据目录，之后重启保持不变，观众信任一次即可；仅在主机局域网 IP 变化时重新生成）；也支持在「网络设置」指定合法的域名证书（PEM 证书链 + 私钥路径，支持文件选择对话框），观众端不再出现任何证书警告。自签模式下浏览器首次访问会提示「不安全」，点「高级 → 继续前往」即可。走 HTTPS 是为了满足 WebCodecs 的安全上下文要求——观众端 H.264 硬解只在 HTTPS / localhost 页面可用。自定义证书在应用端口前即完成校验（证书与私钥不匹配会被直接拒绝，不影响正在运行的服务）。WebSocket 仅接受本服务自己页面的连接（Origin 校验），局域网内其他网页无法接入观看
- 🧱 **防火墙手工配置**：应用不修改系统防火墙；网络设置页提供指引，观众连不上时按提示手工放行端口
- 🔒 **连接密码**：「网络设置」页开启（会话级开关，默认关闭、每次启动需重新开启），开启自动生成 6 位随机密码（大小写字母 + 数字，剔除易混淆字符），可手工修改（4~6 位英文字母 / 数字）、重新生成、一键复制；开启后观众网页端必须输入正确密码才能连接，连续输错 5 次该 IP 锁定 5 分钟，输入正确立即清零错误计数
- 📝 **事件日志**：服务启动 / 观众进出 / 分享状态变化全程留痕，支持清空
- ⚙️ **设置持久化**：端口 / 画质 / 帧率 / 音频 / 麦克风设备与音量 / 自动开始分享 / TLS 证书路径等全部保存于 `config.json`（写入采用临时文件 + 原子替换；文件损坏时自动恢复默认设置并把原文件备份为 `config.json.corrupt`，不会导致无法启动）（连接密码与编码模式为会话级状态，不写入配置文件——编码模式每次启动默认 H.264）

**界面（继承脚手架基座）**

- 🪟 无边框 Fluent 窗口（自绘标题栏 / 侧边栏导航 / 状态栏），浅色 / 深色主题，简体中文 / English i18n
- 💬 右下角 Fluent toast 反馈，弹窗统一 `DialogCard` 基座（拖拽 / 缩放）

## 🛠️ 技术栈与实现

| 层 | 技术 |
|---|---|
| 桌面壳 | Rust、Tauri 2、tauri-plugin-opener |
| 前端 | Vue 3 `<script setup>`、TypeScript strict、Vite 7、Naive UI 2.x、vue-i18n 11 |
| 屏幕采集 | scrap 0.5（Windows DXGI / macOS CoreGraphics / Linux X11） |
| 视频编码 | JPEG：jpeg-encoder（BGRA → JPEG 4:4:4 无色度下采样）；H.264：openh264 软编（整数 BT.601 BGRA→I420 转换，屏幕内容调优，码率随质量滑杆联动 ABR 阶梯） |
| 音频采集 | Windows WASAPI loopback（windows crate 直调）；麦克风 cpal（全平台），开启后与系统声音 20ms 混音推流 |
| 分发服务 | tokio + axum + rustls（HTTPS 自签证书分发静态页 + WebSocket 双向流） |

推流协议：WebSocket 二进制帧，首字节为类型（`1`=JPEG 整帧，`3`=脏区块批次，`4`=H.264 Annex-B 访问单元（`[4][1=IDR|2=增量][AU]`），`2`=i16 48kHz 单声道 PCM 音频 ADPCM，20ms 分片）；控制面为 JSON 文本帧（meta / quality / codec / notice / ping-pong / stats / chat / resend），并含认证握手（need_auth / auth / auth_ok / auth_fail / auth_banned，`auth_banned` 同时承载密码错误锁定与断开观众的 IP 封禁提示，附带剩余秒数）。`meta` 携带显示器信息、音频开关、当前编码模式（`codec`）与 ABR 档位（`abr`），换档广播 `{"type":"quality","level":n}`、切编码广播 `{"type":"codec","codec":...}`；观众端 WebCodecs 从 IDR 内嵌 SPS 推导解码器参数（avc1.PPCCLL），SPS 变化（ABR 改分辨率）自动重配置；`resend` 供观众在画布背板重建（全屏切换 / 窗口缩放）后单播索取缓存关键帧，静态画面也能立即恢复清晰度；聊天面为增量拉取（`chat_since` 轮询 + 服务器主动推送 `chat` / `chat_history` / `chat_err`），系统消息为结构化 `{role:"system", kind, from, ip, text}`，由客户端本地化渲染。

## 📦 环境要求

| 依赖 | 版本 |
|---|---|
| Node.js | ≥ 20.19（推荐 22+） |
| Rust | stable（Windows 需 MSVC toolchain；H.264 编码由 openh264-sys 从源码编译，需 C 编译器） |
| WebView2 | Windows 10/11 通常自带 |
| 观众浏览器（H.264 模式） | 需支持 WebCodecs（Chrome / Edge 102+、Firefox 130+）；JPEG 模式无要求 |
| Linux 运行 | 需桌面会话（X11；Wayland 走 XWayland），音频需 PulseAudio/PipeWire |

## 🚀 快速开始

```bash
# 1. 安装前端依赖
npm install

# 2. 开发模式（首次编译 Rust 需数分钟，窗口自动弹出）
npm run tauri:dev

# 3. 打包安装程序（NSIS / MSI 等）
npm run tauri:build
```

**使用流程**：启动 HiScreen → 服务自动监听 `:7870`（可在「网络设置」改端口）→「开始分享」选择显示器并点击开始（默认不自动分享；如需启动即分享，可手动编辑 `config.json` 的 `autoStart`）→ 观众浏览器打开界面上的地址或扫码即可观看（首次访问会出现自签证书警告，点「高级 → 继续前往」即可；如开启了连接密码，观众还需先输入正确密码）→ 需要互动时在聊天面板（或悬浮聊天窗）与观众文字群聊。

**纯浏览器调试**（不带 Tauri 窗口，后端功能自动降级）：

```bash
npm run dev        # 浏览器打开 http://localhost:1530
```

开发模式下访问 `http://localhost:1530/?tauri-mock=1` 可注入模拟 Tauri 环境（`src/dev-mock.ts`），便于在纯浏览器中调试聊天 / 状态等界面逻辑。

### Windows 本地构建脚本

也可以使用 `build.bat` 一键完成（详见脚本头部注释）：

| 命令 | 说明 |
|---|---|
| `build.bat` | Release 安装包（NSIS / MSI） |
| `build.bat dev` | 开发模式（热重载） |
| `build.bat debug` | 调试包（编译快） |
| `build.bat exe` | 仅调试 exe（最快） |
| `build.bat check` | 前端 typecheck + cargo check 质量门槛 |

### GitHub Actions 自动发布

配置在 `.github/workflows/release.yml`，两种触发方式：

```bash
# 方式一：推送 v* 标签，自动构建四平台并发布 Release
git tag v1.0.0 && git push origin v1.0.0

# 方式二：Actions 页面手动触发（workflow_dispatch），填入版本号
```

- **Windows x64**：NSIS + MSI 安装包、单 exe 绿色便携 zip（解压即用）
- **Linux x64**：AppImage + deb（CI 已安装 libasound2-dev 与 xcb 开发库，供音频 / 屏幕采集链接）
- **macOS arm64**（M 系列）与 **macOS Intel**（在 arm64 runner 上交叉编译）
- 版本号以 tag 为准，构建前自动同步写入 Cargo.toml / package.json

## 📁 目录结构

```
HiScreen/
├─ index.html                     # Vite 入口 HTML
├─ vite.config.ts                 # Vite 配置（@ 别名、1530 固定端口、语言包热刷新插件）
├─ scripts/
│  ├─ gen-icon.mjs                # 纯 JS 生成 1024x1024 源图标（显示器+播放，无图片依赖）
│  └─ sync-version.mjs            # Cargo.toml 版本镜像到 package.json（predev/prebuild 自动执行）
├─ public/
│  ├─ favicon.svg
│  └─ locales/                    # 语言包，一种语言一个 JSON
│     ├─ zh-CN.json
│     └─ en-US.json
├─ src/
│  ├─ main.ts                     # 引导：加载设置 → 应用主题 → 加载语言 → 挂载
│  ├─ App.vue                     # NConfigProvider 接线 + 标题栏/侧边栏/六视图/状态栏骨架
│  ├─ components/
│  │  ├─ TitleBar.vue             # 自绘标题栏
│  │  ├─ Sidebar.vue              # 左侧导航（开始分享/观众管理/网络设置/视频与质量/日志/关于）
│  │  ├─ ShareView.vue            # 开始分享主视图（预览/来源/地址/二维码/聊天面板/事件流）
│  │  ├─ ChatPanel.vue            # 聊天面板（悬浮模式/表情选择/观众数徽章/系统消息渲染）
│  │  ├─ AudienceView.vue         # 观众管理全页（含踢除）
│  │  ├─ AudiencePanel.vue        # 观众表格（昵称列）+ 广播通知（share 页与观众页共用）
│  │  ├─ NetworkView.vue          # 网络设置（端口/地址列表/连接密码/防火墙手工放行指引）
│  │  ├─ QualityView.vue          # 视频与质量全页
│  │  ├─ QualityControls.vue      # 质量/帧率/音频/光标/麦克风控件（视频与质量页）
│  │  ├─ LogView.vue              # 事件日志
│  │  ├─ StatusBar.vue            # 状态栏（服务状态/观众数/版本号）
│  │  ├─ AboutView.vue           # 关于页（版本信息 + 主题/语言切换，侧边栏「关于」进入）
│  │  ├─ DialogCard.vue           # 弹窗统一基础组件（继承脚手架）
│  │  └─ Icon.vue                 # 行内 SVG 图标组件
│  ├─ lib/
│  │  ├─ tauri.ts                 # invoke 封装（api 对象：displays/server/share/chat/logs 等命令）
│  │  ├─ i18n.ts / theme.ts / dialogDrag.ts / appInfo.ts / icons.ts
│  ├─ stores/
│  │  ├─ settings.ts              # 持久化设置（端口/画质/帧率/音频/麦克风设备与音量/自动分享）
│  │  ├─ share.ts                 # 运行时状态：显示器列表/缩略图/服务状态轮询/日志
│  │  ├─ chat.ts                  # 聊天共享状态：消息列表/增量拉取/发送/悬浮窗几何（250×350）
│  │  └─ ui.ts                    # 瞬时 UI 状态（当前视图/弹窗开关）
│  ├─ dev-mock.ts                 # ?tauri-mock=1 时注入模拟 Tauri 环境（纯浏览器调试）
│  ├─ theme/fluent.ts             # Naive UI 浅色/深色 GlobalThemeOverrides
│  └─ styles/global.css           # Fluent 设计令牌（CSS 变量）与基础样式
└─ src-tauri/
   ├─ tauri.conf.json             # productName=HiScreen、devUrl :1530
   ├─ capabilities/default.json   # Tauri 2 权限清单（窗口尺寸/位置/置顶等悬浮窗所需权限）
   ├─ Cargo.toml                  # 版本号唯一来源；lib 名 = HiScreen_lib
   ├─ examples/gen_h264.rs        # 生成 H.264 测试流文件（mock host 回放，观众页 E2E 测试）
   ├─ examples/serve_https.rs     # 无 Tauri 壳启动 HTTPS 服务（TLS 链路 E2E 测试）
   └─ src/
      ├─ main.rs                  # HiScreen_lib::run()
      ├─ lib.rs                   # Builder：MediaState 托管 + 命令注册 + 混音器 + 服务自启动
      ├─ config.rs                # AppConfig：主题/语言/端口/画质/帧率/音频/麦克风设备与音量/自动分享
      ├─ hub.rs                   # 共享中枢：广播通道/观众注册表/聊天记录环/日志环/分享状态/ABR 档位/连接密码与 IP 封禁
      ├─ capture.rs               # 屏幕枚举/采集线程/双编码管线（JPEG 脏区块 + H.264 整帧）/BGRA→I420 转换/预览缩略图
      ├─ cursor.rs                # 鼠标光标 GDI 合成（Windows，推流帧叠加）
      ├─ audio.rs                 # 音频采集（WASAPI loopback / cpal）+ 重采样分片 + 系统声/麦克风混音
      ├─ mic.rs                   # 麦克风采集（cpal 全平台）：设备枚举/音量/电平表
      ├─ commands/mod.rs          # 全部 Tauri 命令（displays/server/share/chat/notice/password/logs）
      └─ server/
         ├─ mod.rs                # axum + rustls HTTPS 服务（自签证书/观众会话/密码认证/IP 封禁/心跳/踢除/ABR 阶梯/聊天室）
         ├─ tls.rs                # 自签 HTTPS 证书（首次生成后持久化在应用数据目录）与自定义 PEM 证书的加载 / 校验（WebCodecs 要求安全上下文）
         └─ viewer.html           # 自包含观众页（视频/音频/电平条/统计/群聊/昵称/旋转/锐利切换/全屏/通知/断连与慢网横幅/保持唤醒/WebCodecs H.264 解码）
```

## 📖 常见开发指南

**新增一种语言**：① 在 `public/locales/` 新增 JSON（结构照抄 `zh-CN.json`）→ ② `src/lib/i18n.ts` 的 `LANGUAGE_PREFERENCES` 追加 locale → ③ `AboutView.vue` 的 `languageOptions` 追加选项。

**新增 Tauri 命令（IPC）**：① `src-tauri/src/commands/mod.rs` 写 `#[tauri::command]` → ② `lib.rs` 的 `invoke_handler!` 注册 → ③ `src/lib/tauri.ts` 的 `api` 对象封装，组件内调用。

**调整推流参数**：采集 fps / JPEG 质量经 `Hub` 的原子量实时生效（`update_share_params` 命令）；ABR 阶梯见 `server/mod.rs` 的 `LADDER` 常量（每档为 fps / JPEG 质量 / 最大宽度三元组，`L0` 即用户设置本身、分辨率上限 `STREAM_MAX_WIDTH`；观众全部离开后自动回到 `L0`，下次不会以降档画质开场）；观众页协议见 `server/viewer.html` 头部注释与 `server/mod.rs` 的 `handle_control`。

**macOS 麦克风权限**：麦克风采集受 macOS TCC 权限管控，`src-tauri/Info.plist` 的 `NSMicrophoneUsageDescription` 必须存在（打包时 Tauri 会自动合并）。权限被拒时 CoreAudio 不报错、只送全零采样（表现为电平恒为 -90 dB），`src/mic_perm.rs` 负责检测并在授权后自动恢复采集。测试请用打包后的 .app（`tauri dev` 运行的裸二进制权限归属终端应用）；改过授权状态可用 `tccutil reset Microphone com.hicode.hiscreen` 重置后再弹窗。

**注意事项**：`server/viewer.html` 通过 `include_str!` 编译期嵌入二进制，改动后需重新编译（`npm run tauri:dev` 重启）才会生效，观众页路由已带 `no-store` 缓存头避免浏览器使用旧缓存。

## 📄 相关文档

- [README_EN.md](README_EN.md) — English documentation
- [build.bat](build.bat) — Windows 本地构建脚本用法
