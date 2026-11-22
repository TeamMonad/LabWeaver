import type { EffectiveProjectRole } from '@labweaver/client-sdk'

type Role = EffectiveProjectRole | null | undefined

/**
 * Resource "Operate": stop, terminals, VNC/serial consoles, tunnels, file
 * writes, executions and cancelling them. Organization administrators operate
 * what exists; viewers only read. The services still check every request, so
 * this only decides which controls are offered.
 */
export function canOperate(role: Role): boolean {
  return canMutate(role) || role === 'org_admin'
}

/**
 * Resource "Mutate": create, start, update, delete, manifests, artifact
 * publish/delete, renewals and retries. Only project owners and editors, and
 * platform administrators.
 */
export function canMutate(role: Role): boolean {
  return role === 'owner' || role === 'editor' || role === 'platform_admin'
}

/** Organization administrators reach a project through their organization, not membership. */
export function isOrgAdmin(role: Role): boolean {
  return role === 'org_admin'
}
