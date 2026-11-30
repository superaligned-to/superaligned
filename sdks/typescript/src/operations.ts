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
  graphsTraverse: op('graphs.traverse', 'POST', '/v1/graphs/{graph}/traverse'),
  graphsPaths: op('graphs.paths', 'POST', '/v1/graphs/{graph}/paths'),
  graphsPagerank: op('graphs.pagerank', 'POST', '/v1/graphs/{graph}/pagerank'),
  graphsCommunitiesRunsCreate: op(
    'graphs.communities.runs.create',
    'POST',
    '/v1/graphs/{graph}/communities/runs',
  ),
  graphsCommunitiesRunsList: op(
    'graphs.communities.runs.list',
    'GET',
    '/v1/graphs/{graph}/communities/runs',
  ),
  graphsCommunitiesRunsGet: op(
    'graphs.communities.runs.get',
    'GET',
    '/v1/graphs/{graph}/communities/runs/{id}',
  ),
  graphsCommunitiesRunsDelete: op(
    'graphs.communities.runs.delete',
    'DELETE',
    '/v1/graphs/{graph}/communities/runs/{id}',
  ),
  graphsCommunitiesRunsCancel: op(
    'graphs.communities.runs.cancel',
    'POST',
    '/v1/graphs/{graph}/communities/runs/{id}/cancel',
  ),
  graphsCommunitiesRunsLevels: op(
    'graphs.communities.runs.levels',
    'GET',
    '/v1/graphs/{graph}/communities/runs/{id}/levels',
  ),
  graphsCommunitiesRunsMembers: op(
    'graphs.communities.runs.members',
    'GET',
    '/v1/graphs/{graph}/communities/runs/{id}/members',
  ),
  graphsCommunitiesEvolution: op(
    'graphs.communities.evolution',
    'GET',
    '/v1/graphs/{graph}/communities/evolution',
  ),
} as const satisfies Record<string, Operation>
