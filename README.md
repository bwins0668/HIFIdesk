# HiResDesk — 高解析无损音乐桌面客户端

HiResDesk 是一款面向 Windows 桌面端打造的 Hi-Res 无损音乐一体化桌面客户端，基于 **Tauri v2 + Rust + React 19 + TypeScript + Tailwind CSS** 构建，集成：

- **官网曲库直连与同步 (`hr.cnhifi.net`)**：支持首页推荐、Hi-Res 专辑库、DSD & WAV 母带、发烧厂牌、更新日志、免费体验、搜索与官方签名游标翻页；支持在线试听流播放与定时新碟检测。
- **合规百度网盘开放平台下载流水线**：基于官方百度网盘开放平台 (`xpan`) OAuth 2.0 API + 应用内嵌 WebView2 授权转存，支持断点续传、磁盘空间预检、下载后自动清理云端临时目录。
- **智能 7z 解压与曲库整理**：内置 `7z.exe` / `7z.dll`，支持加密压缩包自动填入解压密码、分卷识别（`.part1.rar` / `.7z.001` / `.z01+.zip`）、魔数检测、Zip-Slip 路径穿越防护、CP936/GBK 中文编码修复、自动模板化归档与音频存在校验后清理原压缩包。
- **发烧级原生 Hi-Res 音频播放 (`libmpv-2.dll`)**：动态加载 `libmpv-2.dll`，原生支持 FLAC / WAV / DSD (DSF/DFF) / APE / ALAC / `.cue` 分轨播放（自动识别 UTF-8 / GBK / Shift-JIS），支持 Windows **WASAPI 独占输出**与音频设备切换。
- **凭据安全**：站点 Cookie、百度网盘 `SecretKey` / `access_token` / `refresh_token` 以及任务密码全部经 Windows DPAPI (`CryptProtectData`) 加密后写入本地 SQLite，不落盘明文凭据。

---

## 快速上手：百度网盘开放平台个人 AppKey 配置指南

HiResDesk 严格遵循合规原则，不使用任何第三方黑解/解析站或共享 Cookie 池，仅通过百度网盘官方开放平台 (`xpan`) API 访问**您本人账号**下的应用专属目录 `/apps/<App目录名>/`。

### 申请步骤（完全免费，个人开发者即可）

1. 使用您的百度账号登录 **[百度网盘开放平台](https://pan.baidu.com/union/console/applist)**。
2. 点击 **「创建应用」**：
   - 应用类型：选择 **「软件应用」** 或 **「个人/工具类」**。
   - 填写应用名称（例如 `HiResDesk`），记录系统分配的 **应用目录名**（通常与创建时填写的应用目录一致，例如 `HiResDesk`，对应网盘路径 `/apps/HiResDesk/`）。
3. 进入应用详情页，获取：
   - **AppKey**
   - **SecretKey**
4. 在应用详情页的 **「安全设置 / 回调地址」** 中：
   - 方式 A（推荐，浏览器自动回调）：添加 `http://127.0.0.1`（或允许本地回环回调）。
   - 方式 B（通用 OOB 模式，无需配置回环端口）：使用百度默认 `oob` 授权码模式，授权后复制页面显示的授权码粘贴回软件即可。
5. 打开 HiResDesk → **「账号与设置」→「百度网盘集成」**：
   - 填入 `AppKey`、`SecretKey` 与 `应用目录名`（如 `HiResDesk`）。
   - 直接点击 **「一键登录并授权百度网盘」**，在弹出的内置网盘窗口登录账号并点一次「授权」，即可一步同时完成**网页转存登录态持久化**（`%LOCALAPPDATA%\HiResDesk\webview_baidu`）与 **OAuth 令牌自动绑定**。
   - 随后在专辑卡片悬停或详情页点击 **「一键下载」**，即可全自动完成高速转存 → 多连接并发下载 → 解压 → 入库。

---

## 本地构建与打包

### 环境要求

- Windows 10/11 x64（已安装 Microsoft Edge WebView2 Runtime）
- Node.js 20+ & npm
- Rust stable (`x86_64-pc-windows-msvc`) & Visual Studio C++ Build Tools
- 原生依赖已置于 `src-tauri/resources/`：`7z.exe`、`7z.dll`、`libmpv-2.dll`、`site_rules.json`

### 开发与测试

```powershell
# 安装前端依赖
npm install

# 前端类型检查与构建
npx tsc --noEmit
npm run build

# 后端单元测试（包含 DPAPI、SQLite、站点解析、7z 实测解压、libmpv 动态加载）
cd src-tauri
cargo test
```

### 打包 NSIS 安装包与单文件绿色便携版

```powershell
# 1. 标准 Windows NSIS 安装包（输出至 src-tauri/target/release/bundle/nsis/）
npm run tauri build

# 2. 单文件绿色便携版 EXE（输出至 dist-portable/HiResDesk-Portable.exe）
powershell -ExecutionPolicy Bypass -File scripts/build-portable-exe.ps1
```

运行 `HiResDesk-Portable.exe` 时，程序会自动校验 SHA-256 指纹并将缺失或变更的运行时文件释放至 `%LOCALAPPDATA%\HiResDesk\runtime\<version>\`，随后直接启动主程序（后续启动秒开，无需重复释放）。
