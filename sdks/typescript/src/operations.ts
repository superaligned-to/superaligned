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
  graphsList: op('graphs.list', 'GET', '/v1/graphs'),
  graphsCreate: op('graphs.create', 'POST', '/v1/graphs'),
  graphsGet: op('graphs.get', 'GET', '/v1/graphs/{graph}'),
  graphsDelete: op('graphs.delete', 'DELETE', '/v1/graphs/{graph}'),
  graphsNodesList: op('graphs.nodes.list', 'GET', '/v1/graphs/{graph}/nodes'),
  graphsNodesGet: op('graphs.nodes.get', 'GET', '/v1/graphs/{graph}/nodes/{id}'),
  graphsNodesErase: op('graphs.nodes.erase', 'DELETE', '/v1/graphs/{graph}/nodes/{id}'),
  graphsEdgesList: op('graphs.edges.list', 'GET', '/v1/graphs/{graph}/edges'),
  graphsEdgesGet: op('graphs.edges.get', 'GET', '/v1/graphs/{graph}/edges/{id}'),
  graphsMutate: op('graphs.mutate', 'POST', '/v1/graphs/{graph}/mutate'),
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
  graphsProjectionsList: op('graphs.projections.list', 'GET', '/v1/graphs/{graph}/projections'),
  graphsProjectionsPut: op('graphs.projections.put', 'PUT', '/v1/graphs/{graph}/projections/{id}'),
  graphsProjectionsGet: op('graphs.projections.get', 'GET', '/v1/graphs/{graph}/projections/{id}'),
  graphsProjectionsDelete: op(
    'graphs.projections.delete',
    'DELETE',
    '/v1/graphs/{graph}/projections/{id}',
  ),
  graphsProjectionsVersions: op(
    'graphs.projections.versions',
    'GET',
    '/v1/graphs/{graph}/projections/{id}/versions',
  ),
  graphsProjectionsResolve: op(
    'graphs.projections.resolve',
    'GET',
    '/v1/graphs/{graph}/projections/{id}/resolve',
  ),
  graphsAliasesList: op('graphs.aliases.list', 'GET', '/v1/graphs/{graph}/aliases'),
  graphsAliasesCommit: op('graphs.aliases.commit', 'POST', '/v1/graphs/{graph}/aliases'),
  graphsSourceTurnsRecord: op(
    'graphs.sourceTurns.record',
    'POST',
    '/v1/graphs/{graph}/source-turns',
  ),
  graphsSourceTurnsList: op('graphs.sourceTurns.list', 'GET', '/v1/graphs/{graph}/source-turns'),
  graphsSourceTurnsGet: op('graphs.sourceTurns.get', 'GET', '/v1/graphs/{graph}/source-turns/{id}'),
  graphsNodesBumpRecurrence: op(
    'graphs.nodes.bumpRecurrence',
    'POST',
    '/v1/graphs/{graph}/nodes/{id}/recurrence',
  ),
  graphsCorrectionsCandidates: op(
    'graphs.corrections.candidates',
    'POST',
    '/v1/graphs/{graph}/corrections/candidates',
  ),
  graphsExtractionSnapshot: op(
    'graphs.extraction.snapshot',
    'GET',
    '/v1/graphs/{graph}/extraction/snapshot',
  ),
  graphsTraverse: op('graphs.traverse', 'POST', '/v1/graphs/{graph}/traverse'),
  graphsPaths: op('graphs.paths', 'POST', '/v1/graphs/{graph}/paths'),
  graphsPagerank: op('graphs.pagerank', 'POST', '/v1/graphs/{graph}/pagerank'),
} as const satisfies Record<string, Operation>
