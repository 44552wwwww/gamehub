# Third-party notice: bundled OpenList

GameHub 的内置版安装包包含未经修改的 **OpenList v4.2.10**（Windows amd64）。
它由 GameHub 作为仅监听 `127.0.0.1` 的本机连接器子进程启动，用来为最终用户提供
OpenList 自己的网页配置界面和 WebDAV 服务。GameHub 不把任何人的夸克令牌、
OpenList 数据目录、DPAPI 密文或已绑定账号打包进安装包。

- Upstream: https://github.com/OpenListTeam/OpenList
- Release tag: `v4.2.10`
- Upstream binary commit reported by `openlist.exe version`: `7c26f10`
- Binary SHA-256: `23578aabc8e04770fc75b705e7ad50f7391b03f6ec7f68957fa89b7b03b3761d`
- License: **GNU Affero General Public License v3.0 (AGPL-3.0)**. 随安装包附带完整许可
  文本 `openlist/LICENSE`；对应源码可从上游标签
  https://github.com/OpenListTeam/OpenList/tree/v4.2.10 获取。

GameHub does not modify OpenList. If this bundle is changed to modify OpenList, the
modifying distributor must mark the changes and provide the Corresponding Source for
the modified OpenList as required by AGPL-3.0. The OpenList project is provided
without warranty; see `openlist/LICENSE` for the complete terms.

来源与许可说明：OpenList 项目 README/许可证及 OpenList 文档
(https://github.com/OpenListTeam/OpenList, https://doc.oplist.org/terms) 标明
AGPL-3.0。安装包内保留上游 LICENSE，并在 GameHub 的连接界面与最终构建记录中标注。

下载/准备构建资源：在拥有网络的开发机上运行 `scripts/openlist/fetch-embedded.ps1`
（从上游 v4.2.10 release 获取 `openlist.exe` 并核对上述 SHA-256）。二进制被
`.gitignore` 排除，不提交到 Git 仓库；正式安装包构建时由 Tauri `bundle.resources`
将其打包进去。若上游 release 文件名变化，请先核对 SHA-256 再调整脚本 URL。
