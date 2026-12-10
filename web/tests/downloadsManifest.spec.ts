import { describe, expect, it, vi } from 'vitest'
import { loadDownloadManifest, parseDownloadManifest } from '@/utils/downloads'

const manifest = { file: 'labweaver-cli-0.2.0.tgz', sha256: 'a'.repeat(64), version: '0.2.0' }

describe('download manifest', () => {
  it('accepts the generated manifest', () => {
    expect(parseDownloadManifest(manifest)).toEqual(manifest)
  })
  it('refuses a file that is not an npm tarball', () => {
    expect(() => parseDownloadManifest({ ...manifest, file: '../cli.tgz' })).toThrow(/包文件名/)
  })
  it('refuses a manifest without a lowercase sha256', () => {
    expect(() => parseDownloadManifest({ ...manifest, sha256: 'A'.repeat(64) })).toThrow(/sha256/)
  })
  it('reports the HTTP status when the manifest is missing', async () => {
    const fetchManifest = vi.fn().mockResolvedValue({ ok: false, status: 404, json: async () => ({}) })
    await expect(loadDownloadManifest(fetchManifest as unknown as typeof fetch)).rejects.toThrow('HTTP 404')
  })
  it('fetches the manifest from the static downloads directory', async () => {
    const fetchManifest = vi.fn().mockResolvedValue({ ok: true, status: 200, json: async () => manifest })
    await expect(loadDownloadManifest(fetchManifest as unknown as typeof fetch)).resolves.toEqual(manifest)
    expect(fetchManifest).toHaveBeenCalledWith('/downloads/manifest.json', expect.objectContaining({ cache: 'no-store' }))
  })
})

