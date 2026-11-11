import { defineConfig } from '@hey-api/openapi-ts'

export default defineConfig({
  input: '../schemas/openapi/labweaver-public.v1.json',
  output: '../packages/client-sdk/src/generated',
  plugins: ['@hey-api/client-axios'],
})
