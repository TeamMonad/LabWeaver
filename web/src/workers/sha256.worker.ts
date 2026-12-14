import { sha256 } from '@noble/hashes/sha2.js'
import { bytesToHex } from '@noble/hashes/utils.js'

const HASH_CHUNK_BYTES = 8 * 1024 * 1024

interface HashRequest {
  file: Blob
}

type HashResponse =
  | { type: 'progress'; percent: number }
  | { type: 'done'; digest: string }
  | { type: 'error'; message: string }

self.onmessage = async (event: MessageEvent<HashRequest>) => {
  try {
    const { file } = event.data
    const hasher = sha256.create()
    if (file.size === 0) {
      const msg: HashResponse = { type: 'done', digest: bytesToHex(hasher.digest()) }
      self.postMessage(msg)
      return
    }
    for (let offset = 0; offset < file.size; offset += HASH_CHUNK_BYTES) {
      const chunk = await file.slice(offset, offset + HASH_CHUNK_BYTES).arrayBuffer()
      hasher.update(new Uint8Array(chunk))
      const percent = Math.round((Math.min(offset + HASH_CHUNK_BYTES, file.size) / file.size) * 100)
      const progress: HashResponse = { type: 'progress', percent }
      self.postMessage(progress)
    }
    const done: HashResponse = { type: 'done', digest: bytesToHex(hasher.digest()) }
    self.postMessage(done)
  } catch (error) {
    const err: HashResponse = {
      type: 'error',
      message: error instanceof Error ? error.message : '计算 SHA-256 失败。',
    }
    self.postMessage(err)
  }
}
