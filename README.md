# 黄昏启动器（dusk-launcher）

面向 Minecraft 枪战服务器的专用启动器，基于 [Phanerite Core](https://crates.io/crates/phanerite-core) 0.1.1 构建。

**核心约束**：枪战服务器要求所有玩家在进服前持有**完全一致**的整合包内容。
因此本启动器把「版本对齐」放在 `launch()` 之前当作硬前置条件——不存在「先进入游戏、再后台更新」的路径。
任何阶段失败都只上报阶段与原因，**没有**回退到旧版本启动的分支。

## 快速开始

```bash
# 编译（默认带图形界面）
cargo build --release

# 首次运行：打开窗口（默认离线账号，数据目录 ./dusk-data）
./target/release/dusk-launcher --offline PlayerName

# 不想开窗口（服务器 / 远程 shell / CI）
./target/release/dusk-launcher --console --offline PlayerName

# 外置登录（Authlib-Injector / Yggdrasil）
./target/release/dusk-launcher \
  --external https://littleskin.cn/api/yggdrasil \
  --username someone --password secret

# 只检测远端版本，不安装不启动
./target/release/dusk-launcher --check-only

# 禁用镜像（境外玩家，或 BMCLAPI 故障时的逃逸通道）
./target/release/dusk-launcher --no-mirror
```

> **第一次运行会失败，这是设计如此。** `REMOTE_MRPACK_URI` 出厂是占位地址
> `https://example.invalid/dusk/gunpack.mrpack`，一定拉不到包。启动器会明确报
> 「阶段一 · 拉取远端整合包 失败」并在界面上直接告诉你怎么改——宁可显式失败，
> 也不让玩家装出一份错的整合包。
>
> 正式分发前，把它换成服主自己的 mrpack 地址（见「配置」），或临时用
> `--remote <地址>` 指定。注意启动器只通过 HTTP(S) 拉包，本地文件需要先用
> 静态服务暴露出来。

## 图形界面

默认启动即开窗（egui/eframe，纯 Rust、不依赖 webview）：

```text
黄昏启动器  · 枪战服务器专用
────────────────────────────────
阶段二 · 下载文件
[██████████████░░░░░░░░░░░░]  48%
312.4 / 640.1 MiB
任务：1832/4007 完成 · 8 个进行中 · 8.2 MiB/s
```

- **进度是真实的**，不是装饰：数据来自 Phanerite Core `DownloadGroup` 的
  `Monitor`（`current`/`total`/`finished`/`downloading`），安装阶段由一条
  250 ms 的轮询线程写入快照。
- **界面不参与任何安装决策**。流水线仍在后台线程跑同一套编排，界面只读
  进度快照；关掉窗口不会让流程停在「半个整合包」的中间态。
- **失败时给出阶段与原因**，并在阶段一失败时额外说明该怎么修（见上）。
- **中文字体**：egui 自带字体没有中日韩字形，启动器会在
  Windows（`msyh.ttc` 等）/ macOS（`PingFang`）/ Linux（`Noto Sans CJK`、
  `WenQuanYi`）的常见路径里找 CJK 字体挂成回退族；都找不到时界面会显式提示，
  而不是让玩家看一屏方块。
- **窗口创建失败自动退回控制台**（无显示环境的 CI、远程 shell），不会卡住。

编译选项：

```bash
cargo build --release                                  # 默认带界面
cargo build --release --no-default-features            # 纯文本版（不编译 eframe）
cargo build --release --features gui-screenshot        # 仅供验证：第 2 帧截图后退出
```

`gui-screenshot` 只是给 CI 出图用的调试开关，它会打开 eframe 的 `__screenshot`。

## 流水线

```text
[1/4]  阶段一     remote    条件请求 + 哈希比对，判定是否需要安装/更新
[2/4]  阶段二/三  install   mrpack 解析 → Core 实例 → files[] 转下载任务
                           → overrides 落盘 → 同一个 Downloader 执行全部任务
                           → 逐文件 SHA1/SHA512 校验 + 重试 + 完整性闸门
[3/4]  阶段五     state     校验通过后原子切换生效指针，再清理旧实例
[4/4]  阶段四     launch    JavaManager 备 Java、构造账号、launch 并等待进程退出
```

进度编号是 **4 步**（对应界面与控制台上的 `[n/4]`），而设计上的阶段是五个：
阶段三是阶段二安装过程中的下载与校验，所以合并显示；阶段五的切换必须排在
阶段四启动之前。

### 阶段一：拉取与版本检测

- 远端地址是**编译期常量**（`config::REMOTE_MRPACK_URI`），玩家无法在本地改动。
- 优先走**条件请求**：把上次成功安装时存下的 `ETag` / `Last-Modified` 带给服务端，
  回 `304 Not Modified` 即视为远端未变，连包体都不下载。
- 否则**流式**下载整包到 `cache/mrpack/<sha512>.mrpack`（不整包进内存），算 SHA512 后
  从 ZIP 里读 `modrinth.index.json` 的 `versionId`。
- 判定**保守**，下列任一情况都判为「需要安装/更新」：
  1. 本地没有安装记录
  2. 实例目录或实例根下的 `modrinth.index.json` 不存在
  3. 本地 `versionId` 为空
  4. 本地清单 SHA512 与安装时的记录不一致（被改动 / 写入中断）
  5. 本地 `versionId` 与远端不一致
  6. 远端没有可用 `versionId` 时，退化为清单哈希比对且不一致

只有「`versionId` 相同 **且** 本地清单哈希校验通过」才算对齐。
远端 URI 指向的文件若不带稳定的 `versionId`，不会被视为错误，而是自动退化为
「远端清单哈希 vs 本地清单哈希」比对（这也是任务要求的兜底路径）。

### 阶段二：mrpack 安装编排

Core 的 `Instance::install` 只生成原版/加载器层面的下载任务，mrpack 的 `files[]` 与
`overrides/` 由本启动器自行转译：

- `files[]` → Core 的 `DownloadTask`，目标为 `实例根 / file.path`，
  文件名与大小一并传入以便显示进度。
- `overrides/` 与 `client-overrides/` → 解到实例根。
  顺序固定为 `overrides` → `client-overrides`，**两者都覆盖** `files[]` 下载的同名文件
  （这就是 mrpack 的既定语义，有单元测试固定该行为）。
- `dependencies` 的 `minecraft` 用来选原版清单并交给 `Instance::create`；
  `fabric-loader` / `neoforge` 的版本号用来在 `install_loader` 的选取闭包里精确匹配。
- 存在 `env.client == "unsupported"` 的条目 → **直接拒绝整个包**。
  枪战服务器不允许客户端缺件进服，缺件会导致反作弊或同步失败。

**关于「实例根」**：Core 把 `--gameDir` 设为 `versions/{id}/`（而不是存储根），
所以 mrpack 的 `files[].path` 与 `overrides/` 都落在 `versions/{id}/` 下，
和客户端 jar、`native/` 同级。这正好符合 mrpack 规范里「相对于实例根」的定义。

### 阶段三：下载执行与镜像加速

- 所有任务（mrpack `files[]` + Core 生成的原版/加载器/库任务）交给**同一个** `Downloader`
  执行，并发由 `config::DOWNLOAD_CONCURRENCY`（默认 16，`--concurrency` 可调）决定。
  默认值取 16 而不是更高：`RawDownloader` 的小文件缓冲池默认就是 16 个，并发再高
  也只是排队等缓冲；实测在受限链路下把并发拉到 32 反而会整体停滞（见下「验证情况」）。
- 镜像通过 Core 的 `Mirror` trait 接入：`DuskMirror` 组合了
  1. Core 自带的 `Bmclapi`（原版清单、assets、libraries、各家加载器 maven、authlib-injector）
  2. 可选的 Modrinth / GitHub 路径前缀代理（`--modrinth-mirror`）
- 镜像按 BMCLAPI 使用声明的要求在启动时打印来源。
- **哈希校验不静默放行**：每个 `files[]` 文件在落盘后立即校验
  （SHA512 优先，退 SHA1），失败则删掉重下，最多重试 `config::FILE_VERIFY_RETRIES`（2）次，
  仍不匹配就**中止启动**并列出具体文件。
- 最后再跑一遍 Core 的 `check_full` 作为原版/加载器文件的完整性闸门，缺什么补什么。

### 阶段四：Java 与账号

- `JavaManager::get_or_install::<Zulu>(major)`：主版本号取自 Core 实例的 `java_major()`。
- 账号支持两种，覆盖枪战服务器的常见形态：
  - **离线账号**：`auth::offline`
  - **外置登录**：`auth::yggdrasil` + `inject(&storage)` 注入 authlib-injector
- 强制登录微软正版不是本启动器的路径（`config::USE_MICROSOFT_ACCOUNT = false`）。
- `Instance::launch` 只在 `Instance<'_, JavaRuntime, Ready>` 上存在，所以
  「没绑 Java 就启动」「没做完整性断言就启动」在**编译期**就不可能写出来。

### 阶段五：更新语义与失败策略

不保留多版本实例。切换方式是「版本化实例目录 + 原子指针」：

- 每个 `versionId` 对应一个独立实例目录 `versions/dusk-<versionId>/`。
  新版本先整装到这个**全新目录**（等价于临时目录），与生效实例并存。
- 全部校验通过后，原子改写 `launcher-state.json`（先写 `.tmp` 再 `rename`）完成切换。
- 切换成功后才删除旧实例目录，**只删** `dusk-` 前缀的目录，用户自建实例不受影响。

这样做的两个好处：切换是指针级的原子操作，不存在「实例目录暂时消失」的窗口；
`assets` / `libraries` / `runtime` 跨版本共享，更新时只重新下载真正变化的 mod。

失败策略：任何阶段失败都返回带阶段标识的错误并退出码 1，例如

```text
✗ 启动失败
  阶段：阶段三 · 校验文件（verification）
  原因：以下文件在重试 2 次后仍未通过哈希校验，已中止启动：mods/tacz.jar（SHA512 不匹配…）
  已中止。不会以过期或未校验的整合包进入服务器。
```

## 目录布局

```text
dusk-data/                          --data-dir，默认在运行目录下
├── launcher-state.json             生效指针 + 版本 / 哈希 / ETag 记录
├── cache/mrpack/<sha512>.mrpack    内容寻址的包体缓存（只留一份）
└── game/                           Phanerite Core 的 Storage 根
    ├── assets/  libraries/  runtime/    跨版本共享，增量复用
    └── versions/
        └── dusk-1.0.3/                   实例根 == 游戏的 gameDir
            ├── dusk-1.0.3.json           Core 版本清单（含加载器 patch）
            ├── dusk-1.0.3.jar            客户端 jar
            ├── native/                   本地库
            ├── mods/  config/  …         mrpack 的 files[] 与 overrides
            ├── modrinth.index.json       包内清单副本，供下次版本比对
            └── dusk-installed-files.json 装机清单：磁盘真实哈希快照
```

`dusk-installed-files.json` 的存在是因为 mrpack 允许 `overrides/` 覆盖 `files[]` 的同名文件——
被覆盖的文件显然不再匹配 `files[]` 声明的哈希。装机完成后按**磁盘真实内容**快照一次，
启动前用它逐文件校验，既不会误报，也能发现玩家手删或写入中断。

## 配置

| 位置 | 作用 |
|---|---|
| `config::REMOTE_MRPACK_URI` | 编译期固定的远端 mrpack 地址，**必须**替换成服主自己的 |
| `config::DOWNLOAD_CONCURRENCY` | 下载并发度，默认 16（`--concurrency` 可覆盖） |
| `config::DEFAULT_OFFLINE_USERNAME` | 默认离线账号名 |
| `config::AUTHLIB_SERVER` | 外置登录地址；`None` 表示走离线账号 |
| `config::FILE_VERIFY_RETRIES` | 单文件校验失败的重试次数 |
| 环境变量 `DUSK_MODRINTH_MIRROR` | Modrinth / GitHub 路径前缀代理 |
| Cargo feature `gui` | 是否编译图形界面（默认开启） |

命令行参数见 `dusk-launcher --help`。

`--remote` 与 `--no-mirror` 是为联调与故障逃逸准备的：前者会覆盖编译期固定地址并打印告警，
正式分发的启动器不应带这两个参数。

## 工程边界与已知阻塞

Phanerite Core 处于早期阶段，下面几条是**实测**出来的边界，不是推测。

### 1. Core 0.1.1 的两处致命缺陷（已用本地补丁绕过）

`RawDownloader` 构造 HTTP 客户端时未设置 `HttpConfig::received_body_max_len`，
沿用 `trillium-http` 的默认上限 10 MiB，超出即报
`Received body too long. Maximum 10485760 bytes`。
受影响的是原版客户端 jar、Java 运行时压缩包、以及所有超过 10 MiB 的 mod——
等于任何一次真实安装都做不成。

第二个缺陷：`download/extract.rs` 解压时**完全忽略归档里的 Unix 权限位**，
Zulu JRE 解出来的 `bin/java` 是 `0644`：

```text
$ ls -l bin/java
-rw-r--r-- 1 lee lee 18344 bin/java
$ ./bin/java -version
bash: ./bin/java: 权限不够
```

于是 `JavaManager::get_or_install` 装完探测版本时执行失败，该运行时不被登记，
最终返回 `Failed to install java`——**Java 装得上、但永远用不了**。
（Windows 无此问题，只在 Unix 暴露。）

处理方式：把 `trillium-http` 1.8.2 与 `phanerite-core` 0.1.1 源码 vendored 到 `vendor/`，
各打一处最小补丁（`[dusk-patch]` 注释标记），通过 `Cargo.toml` 的 `[patch.crates-io]` 生效。
注意：也曾尝试在调用侧用 `ResponseBody::set_max_len(u64::MAX)` 逐响应解除上限，
**对流式下载路径无效**（实测仍失败），所以最终直接修 `HttpConfig::DEFAULT`。
详见 `vendor/DUSK-PATCHES.md`。**上游修复后应删除 `vendor/` 与 `[patch.crates-io]` 段。**

### 2. Forge 不支持（硬阻塞）

`phanerite-core` 0.1.1 的 `mod_loader::forge` 整个文件被注释掉，Forge 未实现；Quilt 同样未实现。
若目标枪战服务器使用 Forge，本启动器会在**安装任何东西之前**明确拒绝：

```text
阶段：阶段二 · 安装加载器（loader-install）
原因：mrpack 声明的加载器 `forge` 尚不被 Phanerite Core 0.1.1 支持（Forge/Quilt 未实现），
      该枪战整合包无法在当前 Core 版本上安装；请改用 Fabric/NeoForge，或等待 Core 支持
```

Fabric 走纯元数据合并，风险低；NeoForge 需要跑官方安装器（因此必须先绑定 Java），可行但更重。

### 3. BMCLAPI 不代理 Modrinth

Core 自带的 `Bmclapi` 覆盖原版链路（清单 / assets / libraries / 加载器 maven / authlib-injector），
但不认识 `cdn.modrinth.com`——而 mrpack 的 mod 本体正好挂在那里。
所以 mod 文件要么直连，要么用 `--modrinth-mirror` 指定一个路径前缀代理
（如 `https://mod.mcimirror.top/modrinth`）。**具体第三方代理的可用性未验证。**

### 4. 高并发在受限链路上会整体停滞

实测：同一台机器、同一个源站，`--concurrency 32` 下 2 分钟内 assets 完成数停在 15 个不动，
`--concurrency 8` 下 30 秒完成 106 个（约 3.5 文件/秒）。
因此默认并发取 16；若部署环境出现「下载卡住不动」，先用 `--concurrency 8` 复核。
这条**未在真实公网环境复测**，可能是个体网络特性而非普遍规律。

### 5. NeoForge 版本号的坑（已在启动器内处理）

Core 解析 NeoForge maven 元数据时按**最后一个点**切分版本号：
`"21.1.268"` → `minecraft="21.1"`、`neoforge="268"`，
`LoaderMeta::version()` 返回的也只是末段 `"268"`。

而 mrpack 的 `dependencies.neoforge` 写的是**完整版本号** `"21.1.268"`。
早期实现直接拿 `neoforge` 字段去比，导致真实整合包被误判为
「NeoForge 21.1.268 在 Minecraft 1.21.1 上不可用」。
正确做法是用 `Display`（`"{minecraft}.{neoforge}"`）比较，已修复并有回归测试固定。

### 6. 条件请求依赖服务端校验头

快路径依赖服务端返回 `ETag` 或 `Last-Modified`。普通静态服务器（nginx、Caddy、`python -m http.server`）
默认都会带；若自建分发端点不返回这两个头，则每次启动都会完整下载一次包体——
功能正确，只是慢。建议部署时确认校验头存在。

## 验证情况

### 已实测通过（真实网络 + 真实 Minecraft 1.20.1）

完整链路在一次真实运行中全部跑通，日志节选：

```text
[1/4] 检查远端整合包：http://127.0.0.1:8764/vanilla.mrpack
  · 远端 versionId：1.0.1-e2e（已下载）
  · 判定：需要更新（本地 1.0.0-e2e → 远端 1.0.1-e2e）
[2/4] 安装并校验整合包（需要更新 → 1.0.1-e2e）
  · 完整性检查：7 项待补齐（第 1 轮）
  · 剩余 7 个解压类任务，对应归档已校验，视为完整
[3/4] 切换生效实例
  · 指针已指向 dusk-1.0.1-e2e
  · 已清理旧实例：dusk-1.0.0-e2e
[4/4] 启动游戏
  · 账号：离线账号 E2EPlayer
  · Java：OpenJDK Runtime Environment 17.0.21.1.1+1-LTS（major 17）
[17:32:34] [Render thread/INFO]: Created: 256x256x4 minecraft:textures/atlas/chest.png-atlas
```

具体逐项：

| 能力 | 结果 |
|---|---|
| 拉取 mrpack、ZIP 解析、`versionId` 判定 | ✅ |
| 条件请求快路径（`Last-Modified` → `304`，零下载） | ✅ 第二次运行显示「命中缓存」 |
| `VersionIndex::sync` + `Instance::create` | ✅ |
| Java 17 自动安装并可执行（补丁 2） | ✅ `-rwxr-xr-x`，`major 17` |
| 原版客户端 jar / 3600 个 assets / 52 个 Linux libraries 下载（补丁 1） | ✅ 全部哈希校验通过 |
| 完整性闸门收敛、`overrides` 落盘到实例根 | ✅ |
| 生效指针原子切换 + 旧实例清理（只留一个实例目录） | ✅ |
| `instance.launch()` → spawn → 等待退出 | ✅ 游戏进入渲染线程后由测试手动终止，退出码 143 被正确回传 |
| 更新语义（`1.0.0` → `1.0.1`） | ✅ 判定「需要更新」→ 新实例 → 切换 → 删旧 |

### 单元测试覆盖（87 个）

- mrpack 路径穿越：`..`、绝对路径、盘符、反斜杠变体、NTFS 数据流、Windows 保留名，
  且 `files[]` 违规在**解析阶段**即拒绝，不进入任何下载。
- `env.client == "unsupported"` 拒绝、缺 SHA/缺下载地址拒绝、重复路径拒绝。
- 版本判定：本地缺失 / `versionId` 为空 / 清单哈希不符 / 版本不一致 / 远端无 `versionId`
  时退化为哈希比对——六种情况逐一固定。
- `overrides` 覆盖 `files[]`、`client-overrides` 覆盖 `overrides`。
- 装机清单校验：健康、篡改、删除、缺失清单、清单内非法路径。
- 清理只删 `dusk-` 前缀目录，不动用户自建实例。

### 真实枪战整合包实测（NeoForge 1.21.1）

用一份真实服务器整合包（`test.mrpack`，72 MiB：Minecraft 1.21.1 + NeoForge 21.1.268，
45 个 mod + 4960 个 overrides）跑完整流程：

```text
[1/4] 检查远端整合包
  · 远端 versionId：1.0.0（命中缓存）
  · 判定：已是最新（versionId 一致：1.0.0）
  · 逐文件校验通过（45 个文件）
[2/4] 安装并校验整合包
  · 清单声明 45 个文件
  · 完整性检查：8 项待补齐（第 1 轮）
  · 剩余 8 个解压类任务，对应归档已校验，视为完整
  · 完成：45 个 mrpack 文件 + 3966 个 Core 任务
[3/4] 切换生效实例
  · 指针已指向 dusk-1.0.0
[4/4] 启动游戏
  · Java：OpenJDK Runtime Environment 21.0.13.1+2（major 21）
```

- **NeoForge 安装链路实测通过**：Core 下载并执行了官方安装器
  （`Successfully installed client into launcher`），随后 3966 个 Core 任务
  （assets / libraries / NeoForge 产物）全部下载校验完成。
- **4960 个 overrides 落盘**：实例目录共 5043 个文件。
- **游戏真正跑起来**：在 Xvfb 下启动后 `ModLauncher 11.0.5` 正常拉起，
  OpenAL 初始化、声音引擎启动、贴图图集创建，整合包自带的 HHFPS
  把标题界面替换成枪战服务器 hub，并成功进入世界
  （`Total time to load game and open world was 167.59 seconds`），无崩溃。

> 该整合包在**无可用显示服务**的容器里会在 NeoForge 早期显示窗口阶段退出（退出码 1）。
> 这是环境限制而非打包问题：同一个实例放进 Xvfb 后即可正常启动。

### 图形界面

- **窗口能正常创建并显示中文**：在真实桌面上确认「阶段一 · 拉取远端整合包 失败」
  的界面文案为正常中文，不是方块。
- **失败态文案正确**：出厂占位地址拉不到包时，界面显示阶段一失败并附上两种改法。
- 单元测试覆盖：进度快照（比例钳制、统计字段、失败标记、日志上限、克隆共享）、
  下载速度采样、CJK 字体发现（候选路径命中时能读出字体，缺失目录/超深递归返回 `None`）。

> 视觉回归没做成自动化：本机的 Xvfb + llvmpipe 下 `import`/`ffmpeg` 抓到的是
> 透明缓冲，eframe 自带的 `EFRAME_SCREENSHOT_TO` 同样读到透明帧。
> 中文渲染目前由「字体发现」的单元测试 + 人工确认共同保证。

### 未验证

- **BMCLAPI 镜像的完整下载**：BMCLAPI 的 `302` 会跳到非标准端口（实测 `:4000`），
  当前开发环境的出网策略不放行该端口，因此镜像链路只验证到 URL 重写规则
  （单元测试覆盖 mojang / 资源 / maven / modrinth 各分支），没有跑通完整下载。
  上面的真实安装是 `--no-mirror` 直连完成的。
- **外置登录**：未对接真实 Yggdrasil 服务器实测。
- **Windows / macOS**：补丁 2（权限位）只对 Unix 生效；本机为 Linux，未在其它平台构建。
- **无显示环境下的 NeoForge**：容器内会在早期显示窗口阶段退出，需要 Xvfb 之类的虚拟显示。

## 测试

```bash
cargo test                                    # 87 个单元测试
cargo run --example probe_body_limit          # 验证 Core 补丁是否生效
```

单元测试重点覆盖三块：mrpack 路径安全、清单语义校验、版本判定逻辑。
其中路径穿越与 overrides 覆盖语义是安全相关的核心，用例见 `src/mrpack/path.rs` 与 `src/mrpack/mod.rs`。

## 源码结构

| 文件 | 职责 |
|---|---|
| `src/main.rs` | 五阶段编排、命令行参数 |
| `src/config.rs` | 编译期常量（远端 URI、并发度…） |
| `src/error.rs` | 阶段化错误 `StageError` |
| `src/mrpack/mod.rs` | mrpack 读取：清单、overrides 提取 |
| `src/mrpack/index.rs` | `modrinth.index.json` 模型与语义校验 |
| `src/mrpack/path.rs` | 路径穿越防护 |
| `src/remote.rs` | 阶段一：条件请求与流式拉取 |
| `src/state.rs` | 本地状态与更新判定 |
| `src/install.rs` | 阶段二/三/五：安装编排、校验重试、切换 |
| `src/launch.rs` | 阶段四：Java、账号、启动 |
| `src/mirror.rs` | BMCLAPI + Modrinth 代理组合 |
| `src/hash.rs` | SHA1 / SHA512 校验 |
| `src/progress.rs` | 控制台与界面共用的进度快照 |
| `src/gui.rs` | egui 窗口、CJK 字体探测、速度采样 |

## 许可

MIT OR Apache-2.0。`vendor/phanerite-core` 保留其原始双许可文件。
