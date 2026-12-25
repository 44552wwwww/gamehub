<script setup lang="ts">
import { onBeforeUnmount, onMounted } from 'vue'

const props = withDefaults(
  defineProps<{
    open: boolean
    title: string
    description: string
    confirmLabel: string
    danger?: boolean
    busy?: boolean
  }>(),
  { danger: false, busy: false },
)

const emit = defineEmits<{
  confirm: []
  cancel: []
}>()

function onKeydown(event: KeyboardEvent): void {
  if (event.key === 'Escape' && props.open && !props.busy) emit('cancel')
}

onMounted(() => window.addEventListener('keydown', onKeydown))
onBeforeUnmount(() => window.removeEventListener('keydown', onKeydown))
</script>

<template>
  <Teleport to="body">
    <div v-if="open" class="modal-backdrop" @mousedown.self="!busy && emit('cancel')">
      <section class="action-dialog" role="alertdialog" aria-modal="true" aria-labelledby="action-title" :aria-describedby="'action-desc'">
        <div class="action-icon" :class="{ danger }" aria-hidden="true">{{ danger ? '!' : '?' }}</div>
        <h2 id="action-title">{{ title }}</h2>
        <p id="action-desc">{{ description }}</p>
        <div class="action-dialog-actions">
          <button class="btn btn-quiet-bordered" type="button" :disabled="busy" @click="emit('cancel')">取消</button>
          <button
            class="btn"
            :class="danger ? 'btn-danger' : 'btn-primary'"
            type="button"
            :disabled="busy"
            @click="emit('confirm')"
          >
            {{ busy ? '正在处理…' : confirmLabel }}
          </button>
        </div>
      </section>
    </div>
  </Teleport>
</template>
