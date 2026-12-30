# GameHub UI sounds

`switch/` 包含用户提供的 **Nintendo Switch Sound Effects Library by GammelSami**（30 个 WAV）。`original/` 里「星澜」是原创合成音效（8 个 WAV，由 `scripts/generate_ui_sounds.py` 合成，可随时重新生成；脚本只生成星澜系列，不再触碰雾港文件）。「雾港」的 8 个文件已被 PS5 音效替换。星澜预设里「返回」用 `ps5/menu-out`、「备份成功」用 `ps5/toast`，其余 6 个动作使用星澜自有合成音，全部短于 2 秒。

PS5 音效共 15 个，来自 DeckThemes 的 PS5_Sounds v1.1（按音频内容去重，去掉打字音与消息提示音，全部短于 2 秒）。其中 8 个直接覆盖了 `original/` 里的「雾港」默认预设（`harbor-*.wav`，界面显示名带 `PS5 ·` 前缀），另外 7 个放在 `ps5/` 作为可选素材。这批素材版权归 Sony / PlayStation，仅适合本地个人试用；对外分发安装包前应替换为 CC0 素材。

所有素材均随应用离线分发。

界面使用中文名称，持久化使用不含扩展名的文件名。首次使用选用「雾港」。每套出厂预设的八项动作分别使用不同的音效，用户可以为任意动作选择素材或「无」（`none`）。

| 动作 | 雾港 | 星澜 | Switch 清脆 | 复古街机 |
| --- | --- | --- | --- | --- |
| 焦点移动 `move` | 轻触 | 轻触 | 轻滴 | 按键轻击 |
| 游戏切换 `game` | 拨动 | 星跳 | 短点选 | 关机短音 |
| 页面切换 `page` | 潮涌 | 掠空 | 进退轻响 | 边界轻碰 |
| 确认 `confirm` | 确认 | 确认 | 选中提示 | 进退轻响 |
| 返回 `back` | 返回 | 返回 | 短叩 | 短叩 |
| 启动 `launch` | 启动 | 启动 | 开机短音 | 跳步上行 |
| 备份成功 `success` | 归航 | 星辉 | 清脆双铃 | 跳步短拍 |
| 操作失败 `failure` | 低鸣 | 沉音 | 错误提示 | 错误提示 |

WebView 使用 `gamehub.uiSoundProfiles.v2` 保存当前配置、各套独立搭配和自定义初始值。微调即时保存，不切换到自定义。「恢复默认」只还原当前配置；自定义还原为首次复制或迁移的搭配。兼容读取 `gamehub.uiSoundSelection.v1`、`gamehub.uiSoundPreset.v1` 和 `gamehub.uiSoundCustom.v1`。

仅大屏模式自动播放反馈。桌面模式可手动试听。素材解码失败时使用 Web Audio 合成提示音；选「无」时不加载、不试听，也不合成该动作的声音。
