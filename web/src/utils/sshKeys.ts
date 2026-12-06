/**
 * Account SSH keys: the platform accepts ed25519, ECDSA P-256/P-384 and RSA of
 * at least 3072 bits (checked by the server, which parses the key). The page
 * only catches what is visibly wrong before sending.
 */
export const ACCOUNT_SSH_KEY_TYPES = ['ssh-ed25519', 'ecdsa-sha2-nistp256', 'ecdsa-sha2-nistp384', 'ssh-rsa'] as const

const BASE64 = /^[A-Za-z0-9+/]+={0,2}$/

/** Chinese reason the input cannot be an accepted public key line, or `''`. */
export function sshKeyInputError(input: string): string {
  const value = input.trim()
  if (!value) return '请粘贴一行 SSH 公钥。'
  if (value.includes('PRIVATE KEY')) return '这是私钥，不能上传。请粘贴对应的公钥（.pub 文件的内容）。'
  if (/[\r\n]/.test(value)) return '只能粘贴一行公钥，一次添加一个。'
  const [type, data] = value.split(/\s+/)
  if (!(ACCOUNT_SSH_KEY_TYPES as readonly string[]).includes(type)) {
    return `不支持的公钥类型“${type}”。只接受 ed25519、ECDSA P-256/P-384 或不少于 3072 位的 RSA。`
  }
  if (!data || !BASE64.test(data)) return '公钥格式不正确，应为“类型 base64 [备注]”，例如 ssh-ed25519 AAAA… user@host。'
  return ''
}
