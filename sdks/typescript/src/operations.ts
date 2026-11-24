export interface Operation {
  readonly id: string
  readonly method: 'GET' | 'POST' | 'PATCH' | 'DELETE'
  readonly path: string
}

const op = (id: string, method: Operation['method'], path: string): Operation => ({
  id,
  method,
  path,
})

export const OPERATIONS = {
  health: op('health', 'GET', '/v1/health'),
  memoriesList: op('memories.list', 'GET', '/v1/memories'),
  memoriesSearch: op('memories.list', 'GET', '/v1/memories'),
  memoriesWrite: op('memories.write', 'POST', '/v1/memories'),
  memoriesGet: op('memories.get', 'GET', '/v1/memories/{id}'),
  memoriesUpdate: op('memories.update', 'PATCH', '/v1/memories/{id}'),
  memoriesLink: op('memories.link', 'POST', '/v1/memories/{id}/links'),
  memoriesForget: op('memories.forget', 'DELETE', '/v1/memories/{id}'),
  recallsRun: op('recalls.run', 'POST', '/v1/recalls'),
  recallsList: op('recalls.list', 'GET', '/v1/recalls'),
  recallsFeedback: op('recalls.feedback', 'POST', '/v1/recalls/feedback'),
  turnsSend: op('turns.send', 'POST', '/v1/turns'),
  ingestSend: op('ingest.send', 'POST', '/v1/ingest'),
} as const satisfies Record<string, Operation>
