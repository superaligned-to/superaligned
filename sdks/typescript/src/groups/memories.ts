import { Effect } from 'effect'
import type { RequestOptions, Settings } from '../config.ts'
import type { BfmError } from '../errors.ts'
import { OPERATIONS } from '../operations.ts'
import {
  MemoryAttributesPatch,
  MemoryFile,
  MemoryForgotten,
  MemoryLinksAdd,
  MemoryList,
  MemorySearchPage,
  MemoryWrite,
  MemoryWritten,
} from '../schemas/index.ts'
import { call, pathOf, validated } from '../transport.ts'
import type { ListOptions } from './health.ts'

export interface MemoryFilters extends ListOptions {
  readonly category?: string
  readonly subject?: string
  readonly threadId?: string
  readonly entityRef?: string
  readonly since?: string
  readonly until?: string
}

export interface MemoryListOptions extends MemoryFilters {
  readonly sort?: string
  readonly verbose?: boolean
}

export interface MemorySearchOptions extends MemoryFilters {
  readonly q: string
}

const filters = (opts: MemoryFilters | undefined) => ({
  limit: opts?.limit,
  cursor: opts?.cursor,
  category: opts?.category,
  subject: opts?.subject,
  threadId: opts?.threadId,
  entityRef: opts?.entityRef,
  since: opts?.since,
  until: opts?.until,
})

export const memories = (settings: Settings) => ({
  write: (input: MemoryWrite, opts?: RequestOptions): Effect.Effect<MemoryWritten, BfmError> =>
    validated(MemoryWrite, input, 'memory').pipe(
      Effect.flatMap((body) =>
        call(settings, { op: OPERATIONS.memoriesWrite, body, response: MemoryWritten }, opts),
      ),
    ),
  list: (opts?: MemoryListOptions): Effect.Effect<MemoryList, BfmError> =>
    call(
      settings,
      {
        op: OPERATIONS.memoriesList,
        query: { ...filters(opts), sort: opts?.sort, verbose: opts?.verbose },
        response: MemoryList,
      },
      opts,
    ),
  search: (opts: MemorySearchOptions): Effect.Effect<MemorySearchPage, BfmError> =>
    call(
      settings,
      {
        op: OPERATIONS.memoriesSearch,
        query: { ...filters(opts), q: opts.q },
        response: MemorySearchPage,
      },
      opts,
    ),
  get: (id: string, opts?: RequestOptions): Effect.Effect<MemoryFile, BfmError> =>
    call(
      settings,
      {
        op: OPERATIONS.memoriesGet,
        path: pathOf(OPERATIONS.memoriesGet, id),
        response: MemoryFile,
      },
      opts,
    ),
  update: (
    id: string,
    input: MemoryAttributesPatch,
    opts?: RequestOptions,
  ): Effect.Effect<MemoryFile, BfmError> =>
    validated(MemoryAttributesPatch, input, 'patch').pipe(
      Effect.flatMap((body) =>
        call(
          settings,
          {
            op: OPERATIONS.memoriesUpdate,
            path: pathOf(OPERATIONS.memoriesUpdate, id),
            body,
            response: MemoryFile,
          },
          opts,
        ),
      ),
    ),
  link: (
    id: string,
    input: MemoryLinksAdd,
    opts?: RequestOptions,
  ): Effect.Effect<MemoryFile, BfmError> =>
    validated(MemoryLinksAdd, input, 'links').pipe(
      Effect.flatMap((body) =>
        call(
          settings,
          {
            op: OPERATIONS.memoriesLink,
            path: pathOf(OPERATIONS.memoriesLink, id),
            body,
            response: MemoryFile,
          },
          opts,
        ),
      ),
    ),
  forget: (id: string, opts?: RequestOptions): Effect.Effect<MemoryForgotten, BfmError> =>
    call(
      settings,
      {
        op: OPERATIONS.memoriesForget,
        path: pathOf(OPERATIONS.memoriesForget, id),
        response: MemoryForgotten,
      },
      opts,
    ),
})
