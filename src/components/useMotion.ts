import { nextTick, ref, watch, type WatchSource } from 'vue'

const easing = 'cubic-bezier(.2,.8,.2,1)'

export function prefersReducedMotion() {
  return window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false
}

function canAnimate(element: HTMLElement | null): element is HTMLElement {
  return !!element?.animate && !prefersReducedMotion() && !document.hidden
}

export function useTitleMotion(selection: WatchSource<string | undefined>) {
  const title = ref<HTMLElement | null>(null)
  let last = -Infinity
  watch(selection, (_, previous, onCleanup) => {
    const now = performance.now()
    const rapid = now - last < 200
    last = now
    if (!previous || rapid || !canAnimate(title.value)) return
    const animation = title.value.animate([
      { opacity: .55, transform: 'translateY(5px)' },
      { opacity: 1, transform: 'translateY(0)' },
    ], { duration: 165, easing })
    onCleanup(() => animation.cancel())
  }, { flush: 'post' })
  return title
}

export function useSelectionMotion(selection: WatchSource<string | null>) {
  const container = ref<HTMLElement | null>(null)
  const indicator = () => container.value?.querySelector<HTMLElement>('.selection-indicator') ?? null
  watch(selection, async () => {
    const previous = indicator()
    if (!canAnimate(previous)) return
    const start = previous.getBoundingClientRect()
    await nextTick()
    const current = indicator()
    if (!current || current === previous) return
    const end = current.getBoundingClientRect()
    if (!end.width || !end.height || !start.width || !start.height) return
    const shift = `translate(${start.left - end.left}px, ${start.top - end.top}px)`
    const scale = `scale(${start.width / end.width}, ${start.height / end.height})`
    current.animate([{ transform: `${shift} ${scale}` }, { transform: 'none' }], { duration: 155, easing })
  })
  return container
}
