import { useInfiniteQuery } from "@tanstack/react-query";
import type { ReactElement } from "react";
import { useState } from "react";
import { useRequest } from "../../api/context.tsx";
import { apiErrorMessage } from "../../api/errors.ts";
import { Badge } from "../../controls/badge.tsx";
import { Button } from "../../controls/button.tsx";
import { cx } from "../../controls/cx.ts";
import { TextField } from "../../controls/text-field.tsx";
import { formatAge } from "../../format/age.ts";
import { formatCount } from "../../format/count.ts";
import type { MemoryItem } from "./api.ts";
import { memoryListOptions } from "./api.ts";
import { MemoryDetail } from "./detail.tsx";
import { useSettled } from "./settled.ts";

export type MemoriesPageProps = {
  namespace: string | undefined;
  selected: string | undefined;
  onSelect: (id: string | undefined) => void;
};

function Row({ item, active, onSelect }: { item: MemoryItem; active: boolean; onSelect: () => void }): ReactElement {
  return (
    <li>
      <button type="button" className={cx("memory-row", active && "memory-row--active")} onClick={onSelect}>
        <span className="memory-row__text">{item.content ?? item.title}</span>
        <span className="memory-row__meta">
          {item.category ? <Badge>{item.category}</Badge> : null}
          {item.entityRef ? <span className="mono muted">{item.entityRef}</span> : null}
          {item.created ? <span className="muted">{formatAge(item.created)}</span> : null}
        </span>
      </button>
    </li>
  );
}

export function MemoriesPage({ namespace, selected, onSelect }: MemoriesPageProps): ReactElement {
  const request = useRequest();

  const [text, setText] = useState("");

  const search = useSettled(text.trim(), 250);

  const list = useInfiniteQuery(memoryListOptions(request, namespace, search));

  const items = list.data?.pages.flatMap((p) => p.items) ?? [];

  const total = list.data?.pages[0]?.total;

  return (
    <div className={cx("page", selected && "page--split")}>
      <section className="memory-list" aria-label="Memories">
        <header className="page__head">
          <h1>Memories</h1>
          {total !== undefined ? <p className="muted">{formatCount(total)} current</p> : null}
        </header>
        <TextField
          label="Search memories"
          hideLabel
          type="search"
          placeholder="Search memories"
          value={text}
          onChange={setText}
        />
        {list.error ? (
          <div className="ui-state ui-state--error" role="alert">
            <p>{apiErrorMessage(list.error)}</p>
          </div>
        ) : null}
        {list.isPending ? (
          <div className="ui-state" role="status">
            <span className="ui-state__pulse" aria-hidden="true" />
            <p>Loading…</p>
          </div>
        ) : null}
        <ul className="memory-rows">
          {items.map((item) => (
            <Row key={item.id} item={item} active={item.id === selected} onSelect={() => onSelect(item.id)} />
          ))}
        </ul>
        {list.hasNextPage ? (
          <Button
            size="sm"
            variant="ghost"
            disabled={list.isFetchingNextPage}
            onClick={() => void list.fetchNextPage()}
          >
            {list.isFetchingNextPage ? "Loading…" : "Load more"}
          </Button>
        ) : null}
      </section>
      {selected ? (
        <section className="memory-pane" aria-label="Selected memory">
          <header className="memory-pane__head">
            <span className="mono muted">{selected}</span>
            <Button size="sm" variant="ghost" onClick={() => onSelect(undefined)}>
              Close
            </Button>
          </header>
          <MemoryDetail id={selected} />
        </section>
      ) : null}
    </div>
  );
}
