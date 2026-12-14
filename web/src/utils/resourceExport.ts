import type { Resource } from '@labweaver/client-sdk'

export function isProjectContainer(resource: Resource, projectId: string) {
  const { owner } = resource
  return resource.kind === 'container' && resource.projectId === projectId && owner.projectId === projectId
    && owner.ownerService === 'project' && owner.ownerId === projectId && resource.status !== 'deleted'
}

function object(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

// An agent is identified by its private mount, not by a user-controlled
// image name, profile or environment variable. Never offer a rootfs export.
export function exportSource(resource: Resource, projectId: string, workspaceId?: string) {
  const { owner, kind, spec } = resource
  if (resource.projectId !== projectId || owner.projectId !== projectId || !object(spec)) return null
  if (workspaceId) {
    if (owner.ownerService !== 'workspace' || owner.ownerId !== workspaceId) return null
  } else if (owner.ownerService === 'project') {
    if (owner.ownerId !== projectId) return null
  } else if (kind !== 'vm' || owner.ownerService !== 'workspace') return null
  if (spec.private === true || !['ready', 'stopped'].includes(resource.status)) return null
  if (kind === 'vm') return { filename: 'system.qcow2', capacity: spec.systemDiskGiB }
  if (kind !== 'container') return null
  const volumes = spec.volumes ?? []
  if (!Array.isArray(volumes) || volumes.some((volume) => !object(volume) || volume.mountPath === '/var/lib/labweaver')) return null
  if (!volumes.length) return { filename: 'workspace.tar.gz', capacity: object(spec.profile) ? spec.profile.diskGiB : null }
  const mount = volumes[0]
  if (volumes.length !== 1 || mount.mountPath !== '/workspace' || mount.subPath != null || !mount.resourceId) {
    return { unsupported: true }
  }
  return { filename: 'workspace.tar.gz', sharedId: String(mount.resourceId) }
}

export function sharedExportVolume(volume: Resource, member: Resource, id: string) {
  const { spec, owner } = volume
  return volume.resourceId === id && volume.kind === 'volume' && volume.projectId === member.projectId
    && volume.clusterId === member.clusterId && owner.projectId === member.projectId && owner.ownerService === 'workspace'
    && object(spec) && spec.shared === true && spec.private === false && (spec.backing ?? 'local') === 'local'
    ? spec : null
}
