import { computed, reactive, ref, watch } from 'vue'
export type ThemePreference = 'system' | 'light' | 'dark'
const STORAGE_KEY = 'labweaver-theme-preference'
function readSystemDark(): boolean {
  return window.matchMedia('(prefers-color-scheme: dark)').matches
}
function createThemeStore() {
  const preference = ref<ThemePreference>(
    (localStorage.getItem(STORAGE_KEY) as ThemePreference) || 'system',
  )
  const systemDark = ref(readSystemDark())
  const effectiveTheme = computed<'light' | 'dark'>(() =>
    preference.value === 'system' ? (systemDark.value ? 'dark' : 'light') : preference.value,
  )
  function applyTheme() {
    document.documentElement.setAttribute('data-theme', effectiveTheme.value)
  }
  function setTheme(value: ThemePreference) {
    preference.value = value
    localStorage.setItem(STORAGE_KEY, value)
    applyTheme()
  }
  function listenToSystemTheme() {
    const mediaQuery = window.matchMedia('(prefers-color-scheme: dark)')
    systemDark.value = mediaQuery.matches
    const onChange = (event: MediaQueryListEvent) => {
      systemDark.value = event.matches
      applyTheme()
    }
    mediaQuery.addEventListener('change', onChange)
    applyTheme()
    return () => mediaQuery.removeEventListener('change', onChange)
  }
  watch([preference, systemDark], applyTheme)
  return reactive({
    preference,
    effectiveTheme,
    setTheme,
    applyTheme,
    listenToSystemTheme,
  })
}
let singleton: ReturnType<typeof createThemeStore> | null = null
export function useThemeStore() {
  singleton ??= createThemeStore()
  return singleton
}
