<template>
  <component
    :is="iconComponent"
    :size="pixelSize"
    :stroke-width="1.8"
    :class="['svg-icon', `svg-icon--${size}`]"
    :aria-hidden="ariaLabel ? undefined : 'true'"
    :aria-label="ariaLabel"
    role="img"
  />
</template>
<script setup lang="ts">
import { computed, type Component } from 'vue'
import {
  Activity, ArrowLeft, ArrowLeftRight, BadgeCheck, Bell, Calendar, CalendarClock, Check,
  ChevronDown, ChevronLeft, ChevronRight, Circle, CircleAlert, CircleHelp,
  CirclePlay, ClipboardCheck, ClipboardList, Clock, Coins, Construction, Contrast, Copy, Cpu, Database, Download, FileText,
  Folder, FolderKanban, FolderOpen, Gavel, GitBranch, Globe, Inbox, Info,
  Key, KeyRound, Layers, LayoutGrid, LogIn, LogOut, Megaphone, Menu,
  MessageSquare, Monitor, Moon, Network, RefreshCw, Search, Server, Settings,
  ShieldCheck, SlidersHorizontal, Sun, SunMoon, Terminal, TriangleAlert,
  Unlink, Upload, User, UserCog, Wallet, X,
} from '@lucide/vue'

const ICONS: Record<string, Component> = {
  account_tree: GitBranch,
  apps: LayoutGrid,
  arrow_back: ArrowLeft,
  assignment: ClipboardList,
  badge: BadgeCheck,
  brightness_auto: SunMoon,
  calendar_clock: CalendarClock,
  calendar_month: Calendar,
  campaign: Megaphone,
  check: Check,
  chevron_left: ChevronLeft,
  chevron_right: ChevronRight,
  close: X,
  computer: Monitor,
  construction: Construction,
  content_copy: Copy,
  contrast: Contrast,
  dark_mode: Moon,
  database: Database,
  description: FileText,
  dns: Server,
  download: Download,
  error: CircleAlert,
  expand_more: ChevronDown,
  fact_check: ClipboardCheck,
  feedback: MessageSquare,
  folder: Folder,
  folder_open: FolderOpen,
  folder_shared: FolderKanban,
  gavel: Gavel,
  help: CircleHelp,
  hub: Network,
  inbox: Inbox,
  info: Info,
  key: Key,
  lan: Globe,
  layers: Layers,
  light_mode: Sun,
  link_off: Unlink,
  login: LogIn,
  logout: LogOut,
  manage_accounts: UserCog,
  memory: Cpu,
  menu: Menu,
  monitoring: Activity,
  notifications: Bell,
  pending_actions: Clock,
  person: User,
  play_circle: CirclePlay,
  policy: ShieldCheck,
  refresh: RefreshCw,
  search: Search,
  settings: Settings,
  swap_horiz: ArrowLeftRight,
  terminal: Terminal,
  token: Coins,
  tune: SlidersHorizontal,
  upload: Upload,
  vpn_key: KeyRound,
  wallet: Wallet,
  warning: TriangleAlert,
}

const SIZES = { sm: 16, md: 20, lg: 24, xl: 32 } as const

interface Props {
  name: string
  size?: 'sm' | 'md' | 'lg' | 'xl'
  filled?: boolean
  ariaLabel?: string
}

const props = withDefaults(defineProps<Props>(), {
  size: 'md',
  filled: false,
})

const iconComponent = computed(() => ICONS[props.name] ?? Circle)
const pixelSize = computed(() => SIZES[props.size])
</script>
<style scoped>
.svg-icon { display: inline-flex; flex-shrink: 0; vertical-align: middle; }
</style>
