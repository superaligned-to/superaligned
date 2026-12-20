export interface Operation {
  readonly id: string
  readonly method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE'
  readonly path: string
}

const op = (id: string, method: Operation['method'], path: string): Operation => ({
  id,
  method,
  path,
})

export const OPERATIONS = {
  health: op('health', 'GET', '/v1/health'),
  recallsRun: op('recalls.run', 'POST', '/v1/recalls'),
  graphsList: op('graphs.list', 'GET', '/v1/graphs'),
  graphsCreate: op('graphs.create', 'POST', '/v1/graphs'),
  graphsGet: op('graphs.get', 'GET', '/v1/graphs/{graph}'),
  graphsUpdate: op('graphs.update', 'PATCH', '/v1/graphs/{graph}'),
  graphsDelete: op('graphs.delete', 'DELETE', '/v1/graphs/{graph}'),
  graphsStats: op('graphs.stats', 'GET', '/v1/graphs/{graph}/stats'),
  graphsGc: op('graphs.gc', 'POST', '/v1/graphs/{graph}/gc'),
  graphsNodesList: op('graphs.nodes.list', 'GET', '/v1/graphs/{graph}/nodes'),
  graphsNodesGet: op('graphs.nodes.get', 'GET', '/v1/graphs/{graph}/nodes/{id}'),
  graphsNodesErase: op('graphs.nodes.erase', 'DELETE', '/v1/graphs/{graph}/nodes/{id}'),
  graphsEdgesList: op('graphs.edges.list', 'GET', '/v1/graphs/{graph}/edges'),
  graphsEdgesGet: op('graphs.edges.get', 'GET', '/v1/graphs/{graph}/edges/{id}'),
  graphsApply: op('graphs.apply', 'POST', '/v1/graphs/{graph}/apply'),
  graphsSearchLexical: op('graphs.search.lexical', 'POST', '/v1/graphs/{graph}/search/lexical'),
  graphsQuery: op('graphs.query', 'POST', '/v1/graphs/{graph}/query'),
  graphsOntologyExport: op('graphs.ontology.export', 'GET', '/v1/graphs/{graph}/ontology'),
  graphsOntologyBind: op('graphs.ontology.bind', 'PUT', '/v1/graphs/{graph}/ontology'),
  graphsOntologyImport: op('graphs.ontology.import', 'POST', '/v1/graphs/{graph}/ontology/import'),
  graphsTraverse: op('graphs.traverse', 'POST', '/v1/graphs/{graph}/traverse'),
  graphsRecall: op('graphs.recall', 'POST', '/v1/graphs/{graph}/recalls'),
  graphsEventsEmit: op('graphs.events.emit', 'POST', '/v1/graphs/{graph}/events'),
  graphsEventsList: op('graphs.events.list', 'GET', '/v1/graphs/{graph}/events'),
} as const satisfies Record<string, Operation>
