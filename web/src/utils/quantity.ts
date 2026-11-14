const SUFFIX_FACTOR: Record<string, number> = {
  '': 1,
  m: 1e-3,
  k: 1e3,
  M: 1e6,
  G: 1e9,
  T: 1e12,
  P: 1e15,
  E: 1e18,
  Ki: 2 ** 10,
  Mi: 2 ** 20,
  Gi: 2 ** 30,
  Ti: 2 ** 40,
  Pi: 2 ** 50,
  Ei: 2 ** 60,
}

const QUANTITY = /^(\d+(?:\.\d+)?)(m|k|M|G|T|P|E|Ki|Mi|Gi|Ti|Pi|Ei)?$/

/** A Kubernetes quantity (`55500m`, `263557064Ki`, `4`) as a plain number, or null when unreadable. */
export function parseQuantity(value: string | null | undefined): number | null {
  if (value == null) return null
  const match = QUANTITY.exec(value.trim())
  if (!match) return null
  return Number(match[1]) * SUFFIX_FACTOR[match[2] ?? '']
}

/** CPU cores with at most two decimals. */
export function formatCores(cores: number): string {
  return `${Number(cores.toFixed(2))} 核`
}

/** The integer-or-milli CPU form the Resource service accepts (`4`, `500m`). */
export function validCpuQuantity(value: string): boolean {
  return /^[1-9]\d*m?$/.test(value)
}

/** The binary memory form the Resource service accepts (`8Gi`, `512Mi`, `1073741824`). */
export function validMemoryQuantity(value: string): boolean {
  return /^[1-9]\d*(Ki|Mi|Gi|Ti)?$/.test(value)
}
