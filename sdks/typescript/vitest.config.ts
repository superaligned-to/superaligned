import { fileURLToPath } from 'node:url'
import { defineConfig } from 'vitest/config'

const src = (path: string): string => fileURLToPath(new URL(`./src/${path}`, import.meta.url))

export default defineConfig({
  resolve: {
    alias: [
      { find: '@superaligned/sdk/aclp', replacement: src('aclp.ts') },
      { find: '@superaligned/sdk/schemas', replacement: src('schemas/index.ts') },
      { find: '@superaligned/sdk/errors', replacement: src('errors.ts') },
      { find: '@superaligned/sdk', replacement: src('index.ts') },
    ],
  },
  test: { include: ['test/**/*.test.ts'], testTimeout: 30_000 },
})
