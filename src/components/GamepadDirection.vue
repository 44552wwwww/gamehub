<script setup lang="ts">
const labels = { vertical: '上下', horizontal: '左右' }
defineProps<{ direction: keyof typeof labels }>()
</script>

<template>
  <svg class="gamepad-direction" :data-direction="direction" aria-hidden="true" viewBox="0 0 24 24">
    <path fill="none" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round" opacity=".45"
      d="M8.5 2h7v6.5H22v7h-6.5V22h-7v-6.5H2v-7h6.5Z" />
    <g fill="currentColor" stroke="none" :transform="direction === 'horizontal' ? 'rotate(90 12 12)' : undefined">
      <path d="M8 1.5h8V8l-4 3-4-3Z" />
      <path d="M8 22.5h8V16l-4-3-4 3Z" />
    </g>
  </svg>
  <span class="direction-label">{{ labels[direction] }}</span>
</template>

<style scoped>
svg.gamepad-direction { width: 1.55em; height: 1.55em; flex-shrink: 0; vertical-align: middle; }
.direction-label { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); }
</style>
