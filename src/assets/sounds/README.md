# GameHub UI sounds

The WAVs in `switch/` are the **Nintendo Switch Sound Effects Library by GammelSami**, supplied by the user. All 30 files are bundled locally and are available as choices in the desktop Settings → UI 音效 dialog.

The four action slots can be configured independently. The current defaults are:

- `move` → `tick.wav`
- `confirm` → `select.wav`
- `back` → `enter & back.wav`
- `launch` → `turnon.wav`

The mapping is stored per-user in the webview localStorage (`gamehub.uiSoundSelection.v1`). Add new actions to `src/state/uiSounds.ts` (`UI_SOUND_ACTIONS` + `DEFAULT_UI_SOUNDS`) and call `sound('your-action-id')` in `BigPicture.vue`; the settings dialog, preload and persistence pick them up automatically.

Only the big-picture UI plays sounds. The desktop UI does not play automatic UI sounds.

`BigPicture.vue` also keeps a Web Audio synthesized fallback for the original four action kinds when a selected sample cannot be decoded.
