import type { EffectiveProjectRole } from '@labweaver/client-sdk'
type Role = EffectiveProjectRole | null | undefined
export function canOperate(role: Role): boolean {
  return canMutate(role) || role === 'org_admin'
}
export function canMutate(role: Role): boolean {
  return role === 'owner' || role === 'editor' || role === 'platform_admin'
}
export function isOrgAdmin(role: Role): boolean {
  return role === 'org_admin'
}
