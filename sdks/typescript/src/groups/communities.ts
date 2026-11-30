import { Effect } from 'effect'
import type { RequestOptions, Settings } from '../config.ts'
import type { BfmError } from '../errors.ts'
import { OPERATIONS } from '../operations.ts'
import {
  CommunityEvolutionResponse,
  CommunityRunCancelled,
  CommunityRunDeleted,
  CommunityRunDetail,
  CommunityRunLevelsResponse,
  CommunityRunList,
  CommunityRunMembersResponse,
  CommunityRunRequest,
} from '../schemas/index.ts'
import { call, graphPathOf, validated } from '../transport.ts'

export interface CommunityRunListOptions extends RequestOptions {
  readonly limit?: number
  readonly offset?: number
}

export interface CommunityMembersOptions extends CommunityRunListOptions {
  readonly level?: number
  readonly community?: number
  readonly node_id?: string
}

export interface CommunityEvolutionOptions extends RequestOptions {
  readonly from: string
  readonly to: string
  readonly from_level?: number
  readonly to_level?: number
}

export const communities = (settings: Settings) => ({
  runs: {
    create: (
      graph: string,
      input: CommunityRunRequest = {},
      opts?: RequestOptions,
    ): Effect.Effect<CommunityRunDetail, BfmError> =>
      validated(CommunityRunRequest, input, 'community run request').pipe(
        Effect.flatMap((body) =>
          call(
            settings,
            {
              op: OPERATIONS.graphsCommunitiesRunsCreate,
              path: graphPathOf(OPERATIONS.graphsCommunitiesRunsCreate, graph),
              body,
              response: CommunityRunDetail,
              accept: [200, 201],
            },
            opts,
          ),
        ),
      ),

    list: (
      graph: string,
      opts?: CommunityRunListOptions,
    ): Effect.Effect<CommunityRunList, BfmError> =>
      call(
        settings,
        {
          op: OPERATIONS.graphsCommunitiesRunsList,
          path: graphPathOf(OPERATIONS.graphsCommunitiesRunsList, graph),
          query: { limit: opts?.limit, offset: opts?.offset },
          response: CommunityRunList,
        },
        opts,
      ),

    get: (
      graph: string,
      id: string,
      opts?: RequestOptions,
    ): Effect.Effect<CommunityRunDetail, BfmError> =>
      call(
        settings,
        {
          op: OPERATIONS.graphsCommunitiesRunsGet,
          path: graphPathOf(OPERATIONS.graphsCommunitiesRunsGet, graph, id),
          response: CommunityRunDetail,
        },
        opts,
      ),

    delete: (
      graph: string,
      id: string,
      opts?: RequestOptions,
    ): Effect.Effect<CommunityRunDeleted, BfmError> =>
      call(
        settings,
        {
          op: OPERATIONS.graphsCommunitiesRunsDelete,
          path: graphPathOf(OPERATIONS.graphsCommunitiesRunsDelete, graph, id),
          response: CommunityRunDeleted,
        },
        opts,
      ),

    cancel: (
      graph: string,
      id: string,
      opts?: RequestOptions,
    ): Effect.Effect<CommunityRunCancelled, BfmError> =>
      call(
        settings,
        {
          op: OPERATIONS.graphsCommunitiesRunsCancel,
          path: graphPathOf(OPERATIONS.graphsCommunitiesRunsCancel, graph, id),
          response: CommunityRunCancelled,
        },
        opts,
      ),

    levels: (
      graph: string,
      id: string,
      opts?: RequestOptions,
    ): Effect.Effect<CommunityRunLevelsResponse, BfmError> =>
      call(
        settings,
        {
          op: OPERATIONS.graphsCommunitiesRunsLevels,
          path: graphPathOf(OPERATIONS.graphsCommunitiesRunsLevels, graph, id),
          response: CommunityRunLevelsResponse,
        },
        opts,
      ),

    members: (
      graph: string,
      id: string,
      opts?: CommunityMembersOptions,
    ): Effect.Effect<CommunityRunMembersResponse, BfmError> =>
      call(
        settings,
        {
          op: OPERATIONS.graphsCommunitiesRunsMembers,
          path: graphPathOf(OPERATIONS.graphsCommunitiesRunsMembers, graph, id),
          query: {
            level: opts?.level,
            community: opts?.community,
            node_id: opts?.node_id,
            limit: opts?.limit,
            offset: opts?.offset,
          },
          response: CommunityRunMembersResponse,
        },
        opts,
      ),
  },

  evolution: (
    graph: string,
    opts: CommunityEvolutionOptions,
  ): Effect.Effect<CommunityEvolutionResponse, BfmError> =>
    call(
      settings,
      {
        op: OPERATIONS.graphsCommunitiesEvolution,
        path: graphPathOf(OPERATIONS.graphsCommunitiesEvolution, graph),
        query: {
          from: opts.from,
          to: opts.to,
          from_level: opts.from_level,
          to_level: opts.to_level,
        },
        response: CommunityEvolutionResponse,
      },
      opts,
    ),
})
