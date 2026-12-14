## Tunerift v0.1.9

### 更新 / Changes

- Windows 上同时保存配置时，先关闭临时文件，再对短暂的访问冲突进行有限重试。
  On Windows, concurrent saves now close the temporary file before replacement and retry brief access conflicts.

- 修复恢复会话后换线无效的问题。设置中按 `r` 可开启断流自动重连，默认关闭。每次播放最多重试三次，按空格可取消。
  Switching routes now works after restoring a session. Press `r` in Settings to enable automatic reconnection (off by default). Tunerift retries up to three times per session. Press Space to cancel.
- 修复短音频包导致电平表和频谱静止的问题，减少解码、频谱计算和大目录排序时的内存分配。
  Meters and the spectrum now work with short audio packets. Decoding, spectrum analysis and sorting large directories use fewer allocations.
- 切源时取消旧目录请求，避免旧结果覆盖新缓存。修改别名后重新筛选当前搜索结果。本地和网络订阅列表均限制为 8 MB。
  Switching sources cancels stale requests to keep the cache current. Alias edits refresh local search results. Local and online subscription lists now share an 8 MB limit.
- 同地址自定义电台可独立收藏、排序和设置别名。修复连续添加时列表遗漏的问题。配置保存失败后会自动重试。
  Custom stations sharing a URL now keep separate favorites, sort positions and aliases. Stations added in quick succession all appear in the list. Failed settings saves are retried automatically.

### 升级 / Upgrade

`v0.1.3` 及之后版本的用户可运行 `tunerift update`。更早版本可重新运行 README 中的一键安装命令或下载资源包。

Users of `v0.1.3` or later can run `tunerift update`. For older versions, rerun the one-command installer in the README or download an archive.

### 下载和运行 / Download and run

选择匹配系统及架构的资源包。Windows 下载 `.zip`，Linux / macOS 下载 `.tar.gz`。解压后运行 `tunerift`（Windows 为 `tunerift.exe`）。配置文件会自动生成，无需账号、API Key、Python 或外部播放器。

Linux 需要系统 ALSA 运行库。macOS 若阻止首次运行，请按系统提示允许运行下载的程序。终端需要支持 UTF-8，建议使用支持真彩色和鼠标事件的终端。

资源包包含程序、README、MIT LICENSE 和版本说明。`SHA256SUMS` 可用于校验下载完整性。GitHub 自动附带的 Source code 是源码包，不是可执行程序。

所有可执行资源均由 GitHub Actions 原生构建、测试和打包。电台由第三方提供，可用性和地区限制以各电台为准。
