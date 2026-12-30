<script setup lang="ts">
const paths = {
  grid: 'M3 3h7v7H3ZM14 3h7v7h-7ZM3 14h7v7H3Zm11 0h7v7h-7Z',
  info: 'M22 12a10 10 0 1 1-20 0 10 10 0 0 1 20 0ZM12 11v6m0-10v.5',
  palette: 'M12 2a10 10 0 1 0 0 20c4 0-1-6 4-6h2a4 4 0 0 0 4-4A10 10 0 0 0 12 2ZM6 12v.3M9 7v.3M14 6v.3M18 10v.3',
  sound: 'M3 9v6h4l5 4V5L7 9ZM16 9a4 4 0 0 1 0 6m3-9a8 8 0 0 1 0 12',
  muted: 'M3 9v6h4l5 4V5L7 9Zm13 1 5 5m0-5-5 5',
  play: 'M6 4v16l13-8Z',
  stop: 'M6 4h12a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2Z',
  chart: 'M4 4v16h16M9 15V9m5 6V4m5 11v-4',
  trash: 'M3 6h18M9 6V3h6v3M5 6l1 15h12l1-15M10 10v7m4-7v7',
  clock: 'M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0M12 6v6l4 2',
  history: 'M3 4v6h6M3 10a9 9 0 1 1 2 8M12 7v5l3 2',
  cloud: 'M6 18a5 5 0 0 1-.6-10 7 7 0 0 1 13.2 1A4.5 4.5 0 0 1 18 18Z',
  saved: 'M6 18a5 5 0 0 1-.6-10 7 7 0 0 1 13.2 1A4.5 4.5 0 0 1 18 18M9 16l2.5 2.5L16 13',
  drive: 'M2 14l3-9h14l3 9v5H2ZM2 14h20M6 16.5h.1m3 0h.1',
  upload: 'M3 15v5h18v-5M12 15V3M7 8l5-5 5 5',
  refresh: 'M21 4v6h-6M3 20v-6h6M21 10A9 9 0 0 0 4 8m-1 6a9 9 0 0 0 17 2',
  plus: 'M12 4v16M4 12h16',
  folder: 'M2 18V5h7l2 3h11v10a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2ZM2 11h20',
  more: 'M5 12h.1m6.9 0h.1m6.9 0h.1',
  settings: 'M9 3l1-1h4l1 3 2 1 3-.4 2 3.5-2 2v2l2 2-2 3.5-3-.5-2 1-1 3h-4l-1-3-2-1-3 .5-2-3.5 2-2v-2l-2-2 2-3.5L7 6l2-1ZM16 12a4 4 0 1 1-8 0 4 4 0 0 1 8 0',
  screen: 'M3 4h18v13H3ZM8 21h8M12 17v4',
  chevron: 'm9 5 7 7-7 7',
  back: 'm15 5-7 7 7 7',
  moon: 'M21 14A9 9 0 1 1 10 3a9 9 0 0 0 11 11Z',
}
defineProps<{ name: keyof typeof paths }>()
</script>
<template>
  <svg class="ui-icon" aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor" :stroke-width="name === 'more' ? 3.5 : 1.7" stroke-linecap="round" stroke-linejoin="round">
    <path :d="paths[name]" :fill="name === 'stop' ? 'currentColor' : 'none'" />
  </svg>
</template>
<style scoped>
.ui-icon { width: 1.18em; height: 1.18em; flex-shrink: 0; vertical-align: middle; }
</style>
