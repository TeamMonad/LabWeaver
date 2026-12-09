import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import type * as Sdk from '@labweaver/client-sdk'
import type { Image } from '@labweaver/client-sdk'
import ProjectImagesView from '@/views/resources/ProjectImagesView.vue'

const sdk = vi.hoisted(() => ({
  listImages: vi.fn(),
  createProjectImage: vi.fn(),
  completeProjectImageUpload: vi.fn(),
  deleteProjectImage: vi.fn(),
}))

vi.mock('@labweaver/client-sdk', async (importOriginal) => {
  const actual = await importOriginal<typeof Sdk>()
  return { ...actual, ...sdk }
})

vi.mock('@/composables/useVisiblePolling', () => ({
  useVisiblePolling: vi.fn(),
}))

const IMAGE_ID = '0198f3a4-0000-7000-8000-0000000000e9'
const PROJECT_ID = '0198f3a4-0000-7000-8000-0000000000b1'
const API_URL = 'http://localhost/api/v1/images'

function makeImage(overrides: Partial<Image> = {}): Image {
  return {
    imageId: IMAGE_ID,
    name: 'test-image',
    kind: 'container',
    status: 'ready',
    source: { harbor: { reference: 'harbor.example/test@sha256:abc123' } },
    sizeBytes: 1024 * 1024,
    references: 0,
    projectId: PROJECT_ID,
    ...overrides,
  }
}

afterEach(() => {
  vi.clearAllMocks()
})

describe('ProjectImagesView', () => {
  it('renders empty state when no images', async () => {
    sdk.listImages.mockResolvedValue({ data: { items: [] }, error: null, response: new Response(), request: new Request(API_URL) })

    const wrapper = mount(ProjectImagesView)
    await flushPromises()

    expect(wrapper.find('[data-testid="upload-submit"]').exists()).toBe(true)
    expect(wrapper.text()).toContain('本项目还没有镜像')
  })

  it('renders image list with scan column', async () => {
    const image = makeImage({
      scan: {
        status: 'scanned',
        findings: 3,
        summary: '2 high, 1 medium severity vulnerabilities',
      },
    })
    sdk.listImages.mockResolvedValue({ data: { items: [image] }, error: null, response: new Response(), request: new Request(API_URL) })

    const wrapper = mount(ProjectImagesView)
    await flushPromises()

    expect(wrapper.text()).toContain('test-image')
    expect(wrapper.text()).toContain('3 个发现')
  })

  it('shows error state when list fails', async () => {
    sdk.listImages.mockResolvedValue({
      data: null,
      error: { code: 'forbidden', detail: 'No permission' },
      response: new Response(null, { status: 403 }),
      request: new Request(API_URL),
    })

    const wrapper = mount(ProjectImagesView)
    await flushPromises()

    expect(wrapper.text()).toContain('No permission')
  })

  it('displays different scan statuses', async () => {
    const images = [
      makeImage({ imageId: 'img-1', name: 'scanned', scan: { status: 'scanned', findings: 5, summary: 'test' } }),
      makeImage({ imageId: 'img-2', name: 'unscanned', scan: { status: 'unscanned', summary: 'scan_unavailable' } }),
      makeImage({ imageId: 'img-3', name: 'unsupported', scan: { status: 'unsupported' } }),
      makeImage({ imageId: 'img-4', name: 'no-scan', scan: null }),
    ]
    sdk.listImages.mockResolvedValue({ data: { items: images }, error: null, response: new Response(), request: new Request(API_URL) })

    const wrapper = mount(ProjectImagesView)
    await flushPromises()

    expect(wrapper.text()).toContain('5 个发现')
    expect(wrapper.text()).toContain('未扫描')
    expect(wrapper.text()).toContain('不支持扫描')
    expect(wrapper.text()).toContain('—')
  })
})
