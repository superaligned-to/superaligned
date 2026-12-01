export interface Operation {
  readonly id: string
  readonly method: 'GET' | 'POST' | 'PUT' | 'DELETE'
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
  graphsDelete: op('graphs.delete', 'DELETE', '/v1/graphs/{graph}'),
  graphsNodesList: op('graphs.nodes.list', 'GET', '/v1/graphs/{graph}/nodes'),
  graphsNodesGet: op('graphs.nodes.get', 'GET', '/v1/graphs/{graph}/nodes/{id}'),
  graphsNodesErase: op('graphs.nodes.erase', 'DELETE', '/v1/graphs/{graph}/nodes/{id}'),
  graphsEdgesList: op('graphs.edges.list', 'GET', '/v1/graphs/{graph}/edges'),
  graphsEdgesGet: op('graphs.edges.get', 'GET', '/v1/graphs/{graph}/edges/{id}'),
  graphsApply: op('graphs.apply', 'POST', '/v1/graphs/{graph}/apply'),
  graphsNodesPutVector: op(
    'graphs.nodes.putVector',
    'PUT',
    '/v1/graphs/{graph}/nodes/{id}/vectors',
  ),
  graphsVectorsSearch: op('graphs.vectors.search', 'POST', '/v1/graphs/{graph}/vectors/search'),
  graphsSearchLexical: op('graphs.search.lexical', 'POST', '/v1/graphs/{graph}/search/lexical'),
  graphsSearchHybrid: op('graphs.search.hybrid', 'POST', '/v1/graphs/{graph}/search/hybrid'),
  graphsQuery: op('graphs.query', 'POST', '/v1/graphs/{graph}/query'),
  graphsOntologyExport: op('graphs.ontology.export', 'GET', '/v1/graphs/{graph}/ontology'),
  graphsOntologyImport: op('graphs.ontology.import', 'POST', '/v1/graphs/{graph}/ontology/import'),
  graphsTraverse: op('graphs.traverse', 'POST', '/v1/graphs/{graph}/traverse'),
} as const satisfies Record<string, Operation>
