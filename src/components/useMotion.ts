import { nextTick, ref, watch, type WatchSource } from 'vue'

const easing = 'cubic-bezier(.2,.8,.2,1)'

export function prefersReducedMotion() {
  return window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false
}

function canAnimate(element: HTMLElement | null): element is HTMLElement {
  return !!element?.animate && !prefersReducedMotion() && !document.hidden
}

const edgeOffsets = { up: '0 -5px', down: '0 5px' }
const edgeMotions = new WeakMap<HTMLElement, { direction: string; time: number; animation: Animation }>()

export function edgeFeedback(direction: keyof typeof edgeOffsets, target: Element | null = document.activeElement) {
  if (!(target instanceof HTMLElement) || target === document.body || !canAnimate(target)) return
  const previous = edgeMotions.get(target)
  const time = performance.now()
  if (previous?.direction === direction && time - previous.time < 220) {
    previous.time = time
    return
  }
  previous?.animation.cancel()
  const animation = target.animate([
    { translate: '0 0' }, { translate: edgeOffsets[direction], offset: .35 }, { translate: '0 0' },
  ], { duration: 150, easing, composite: 'add' })
  edgeMotions.set(target, { direction, time, animation })
}

export function useTitleMotion(selection: WatchSource<string | undefined>) {
  const title = ref<HTMLElement | null>(null)
  watch(selection, (_, previous, onCleanup) => {
    if (!previous || !canAnimate(title.value)) return
    const animation = title.value.animate([
      { opacity: 0, transform: 'translate3d(0, 14px, 0)', filter: 'blur(4px)' },
      { opacity: 1, transform: 'translate3d(0, 0, 0)', filter: 'blur(0)' },
    ], { duration: 360, easing, fill: 'both' })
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
