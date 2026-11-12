export interface Seen {
  readonly url: URL
  readonly method: string
  readonly headers: Headers
  readonly body: unknown
}

type Handler = (seen: Seen) => Response | Promise<Response>

export const json = (body: unknown, init?: ResponseInit): Response =>
  new Response(JSON.stringify(body), {
    headers: { 'content-type': 'application/json' },
    ...init,
  })

export const mockFetch = (handler: Handler) => {
  const calls: Seen[] = []
  const fetch: typeof globalThis.fetch = async (input, init) => {
    const text = typeof init?.body === 'string' ? init.body : undefined
    const seen: Seen = {
      url: new URL(String(input)),
      method: init?.method ?? 'GET',
      headers: new Headers(init?.headers),
      body: text === undefined ? undefined : JSON.parse(text),
    }
    calls.push(seen)
    const signal = init?.signal
    const pending = Promise.resolve(handler(seen))
    if (signal === undefined || signal === null) {
      return pending
    }
    return Promise.race([
      pending,
      new Promise<never>((_, reject) => {
        const abort = () => reject(signal.reason ?? new Error('aborted'))
        if (signal.aborted) {
          abort()
        }
        signal.addEventListener('abort', abort, { once: true })
      }),
    ])
  }
  return { fetch, calls }
}

export const never: Handler = () => new Promise<Response>(() => undefined)
