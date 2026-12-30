<script setup lang="ts">
const hints = {
  program: ['1', '选择启动程序', '选择平时用来启动游戏的 .exe，接下来会自动识别存档。'],
  matching: ['1', '正在识别游戏和存档…', ''],
  save: ['1', '核对存档位置', '确认是这款游戏的存档后，点击「保存游戏」。'],
  manual: ['1', '还没有存档位置？', '可以手动添加，也可以先保存游戏，玩一次再查找。'],
  configure: ['2', '设置存档位置', '选择游戏专用的存档目录或文件，再开启自动备份。'],
  path: ['2', '先玩一次，生成存档', '保存进度并退出后，再确认存档位置。也可以现在手动配置。'],
  backup: ['2', '推荐开启自动备份', '打开上方开关，退出游戏时自动备份有变化的存档。'],
  retry: ['2', '未能读取自动备份设置', '点击上方「重试」，确认这款游戏的备份设置。'],
  cloud: ['3', '要在其他电脑上接着玩吗？', '连接网盘后可同步备份，也可以先存在这台电脑。'],
  launch: ['4', '可以开始游戏了', '记得在游戏里保存进度。退出后，在这里查看自动备份结果。'],
}
defineProps<{ step: keyof typeof hints }>()
defineEmits<{ skip: []; connect: []; local: [] }>()
</script>

<template>
  <aside class="guide-hint" :class="`guide-${step}`" aria-label="新手引导">
    <span class="guide-progress">{{ hints[step][0] }} / 4</span>
    <div aria-live="polite">
      <strong>{{ hints[step][1] }}</strong>
      <p v-if="hints[step][2]">{{ hints[step][2] }}</p>
      <div v-if="step === 'cloud'" class="guide-actions">
        <button type="button" class="btn btn-small btn-primary" @click="$emit('connect')">连接夸克</button>
        <button type="button" class="btn btn-small btn-secondary" @click="$emit('local')">暂时仅本地备份</button>
      </div>
    </div>
    <button type="button" class="btn btn-small btn-quiet" @click="$emit('skip')">跳过引导</button>
  </aside>
</template>

<style scoped>
.guide-hint { position: relative; display: flex; align-items: center; flex-shrink: 0; gap: 14px; padding: 13px 16px; margin-top: 18px; border-radius: 12px; background: var(--mint-soft); border: 1px solid color-mix(in srgb, var(--green) 40%, transparent); color: var(--text); font-size: var(--copy); }
.guide-hint > button { margin-left: auto; white-space: nowrap; }
.guide-hint p { margin: 4px 0 0; font-size: var(--small); color: var(--muted); line-height: 1.5; }
.guide-progress { white-space: nowrap; font-size: var(--small); font-weight: 700; color: var(--green); }
.guide-actions { display: flex; gap: 10px; margin-top: 10px; }
.guide-launch, .guide-path { margin: 0 0 15px; }
.guide-backup::before, .guide-retry::before, .guide-configure::before, .guide-launch::before, .guide-path::before { content: ''; position: absolute; top: -9px; left: 75%; border: solid transparent; border-width: 0 8px 8px; border-bottom-color: var(--green); }
.guide-launch::before, .guide-path::before { left: 64px; }
.editor-modal .guide-hint { margin: 12px 24px 0; padding: 10px 14px; }
</style>
