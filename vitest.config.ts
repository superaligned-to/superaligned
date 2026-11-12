import { fileURLToPath } from 'node:url'
import { defineConfig } from 'vitest/config'

const src = (path: string): string => fileURLToPath(new URL(`./src/${path}`, import.meta.url))

export default defineConfig({
  resolve: {
    alias: [
      { find: '@superaligned-to/bfm/schemas', replacement: src('schemas/index.ts') },
      { find: '@superaligned-to/bfm/errors', replacement: src('errors.ts') },
      { find: '@superaligned-to/bfm', replacement: src('index.ts') },
    ],
  },
  test: { include: ['test/**/*.test.ts'], testTimeout: 30_000 },
})
