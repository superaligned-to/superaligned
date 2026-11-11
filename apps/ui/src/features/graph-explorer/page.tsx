import { useForm, useStore } from "@tanstack/react-form";
import { useActorRef, useSelector } from "@xstate/react";
import { Schema } from "effect";
import type { ReactNode } from "react";
import { useCallback, useDeferredValue, useEffect, useMemo, useRef, useState } from "react";
import { Badge } from "../../controls/badge.tsx";
import { Button } from "../../controls/button.tsx";
import { Switch } from "../../controls/switch.tsx";
import { TextField } from "../../controls/text-field.tsx";
import { Toolbar } from "../../controls/toolbar.tsx";
import type { Galaxy, GraphPayload, RawEdge, RawNode, Target } from "../../graph/index.ts";
import { RecallInputSchema, recallLogId } from "./api.ts";
import { liveMachine } from "./live-machine.ts";
import { manualMachine } from "./manual-machine.ts";
import type { ExplorerServices } from "./root.tsx";
import { createGraphSynchronizer, GalaxyStage } from "./stage.tsx";
import { trailIds, trailOfEntry } from "./trail.ts";

const RecallFormSchema = Schema.Struct({ prompt: RecallInputSchema.fields.prompt });

const nodeTitle = (node: RawNode): string =>
  node.content?.split("\n")[0]?.trim() || node.id.replace(/^entity:/, "").replace(/[-_]+/g, " ");

export function ExplorerPage({
  payload,
  services,
  notice,
}: {
  payload: GraphPayload;
  services: ExplorerServices;
  notice: ReactNode;
}): ReactNode {
  const [galaxy, setGalaxy] = useState<Galaxy | null>(null);
  const galaxyRef = useRef<Galaxy | null>(null);

  const [autoRotate, setAutoRotate] = useState(false);
  const [labelsVisible, setLabelsVisible] = useState(true);
  const [showMatches, setShowMatches] = useState(false);
  const [showLive, setShowLive] = useState(false);

  const colors = useMemo(() => {
    const style = getComputedStyle(document.documentElement);

    return { manual: style.getPropertyValue("--ui-accent").trim(), live: style.getPropertyValue("--ui-ok").trim() };
  }, []);

  const manual = useActorRef(manualMachine, {
    input: {
      namespace: payload.namespace,
      sessionKey: services.sessionKey,
      recall: services.api.recall,
      ensureNodes: services.ensureNodes,
      now: () => performance.now(),
      manualColor: colors.manual,
      liveColor: colors.live,
    },
  });

  const live = useActorRef(liveMachine, {
    input: {
      namespace: payload.namespace,
      sessionKey: services.sessionKey,
      readRecallLog: services.queries.readRecallLog,
      play: async (entry, signal) => {
        const trail = trailOfEntry(entry, colors.live, performance.now());

        await services.ensureNodes(trailIds(trail), entry.namespace, signal);

        if (!signal.aborted) {
          manual.send({ type: "LIVE_TRAIL", trail: { ...trail, t0: performance.now() } });
        }
      },
    },
  });

  const selected = useSelector(manual, (snapshot) => snapshot.context.selected);
  const inspector = useSelector(manual, (snapshot) => snapshot.context.inspector);
  const result = useSelector(manual, (snapshot) => snapshot.context.result);
  const recallError = useSelector(manual, (snapshot) => snapshot.context.error);
  const liveDetail = useSelector(manual, (snapshot) => snapshot.context.liveDetail);
  const trails = useSelector(manual, (snapshot) => snapshot.context.trails);
  const focus = useSelector(manual, (snapshot) => snapshot.context.focus);
  const manualBusy = useSelector(
    manual,
    (snapshot) => snapshot.matches("RECALLING") || snapshot.matches("RESOLVING_GRAPH"),
  );

  const liveEnabled = useSelector(live, (snapshot) => !snapshot.matches("PAUSED"));
  const liveStatus = useSelector(live, (snapshot) => snapshot.context.status);
  const liveError = useSelector(live, (snapshot) => snapshot.context.error);

  const manualDefect = useSelector(manual, (snapshot) => (snapshot.status === "error" ? snapshot.error : null));
  const liveDefect = useSelector(live, (snapshot) => (snapshot.status === "error" ? snapshot.error : null));
  const history = useSelector(live, (snapshot) => snapshot.context.history);

  const form = useForm({
    defaultValues: { prompt: "" },
    validators: { onSubmit: Schema.standardSchemaV1(RecallFormSchema) },
    onSubmit: ({ value }) => {
      const decoded = Schema.decodeUnknownEither(RecallFormSchema)(value);

      if (decoded._tag === "Left") {
        return;
      }

      setShowMatches(false);
      setShowLive(false);
      manual.send({ type: "SUBMIT", prompt: decoded.right.prompt });
    },
  });

  const query = useStore(form.store, (state) => state.values.prompt);

  useEffect(() => {
    const visibility = (): void => {
      live.send({ type: document.hidden ? "HIDE" : "SHOW" });

      if (document.hidden) {
        manual.send({ type: "CANCEL" });
      }
    };

    document.addEventListener("visibilitychange", visibility);
    visibility();

    return () => {
      document.removeEventListener("visibilitychange", visibility);
      void services.cancelLiveRequests(payload.namespace);
    };
  }, [live, manual, services, payload.namespace]);

  const synchronizeGraph = useMemo(() => createGraphSynchronizer(services.currentGraph), [services]);

  useEffect(() => {
    if (galaxy) {
      synchronizeGraph(galaxy, payload);
    }
  }, [galaxy, payload, synchronizeGraph]);
  useEffect(() => {
    galaxy?.setTrails(trails);
  }, [galaxy, trails]);
  useEffect(() => {
    galaxy?.setAutoRotate(autoRotate);
  }, [galaxy, autoRotate]);
  useEffect(() => {
    galaxy?.setLabelsVisible(labelsVisible);
  }, [galaxy, labelsVisible]);
  useEffect(() => {
    galaxy?.select(selected);
  }, [galaxy, selected]);

  useEffect(() => {
    if (!galaxy || !focus || manual.getSnapshot().context.focus?.revision !== focus.revision) {
      return;
    }

    synchronizeGraph(galaxy, payload);
    galaxy.focus(focus.ids, 900);
    manual.send({ type: "FOCUS_APPLIED", revision: focus.revision });
  }, [galaxy, payload, focus, manual, synchronizeGraph]);

  const deferredQuery = useDeferredValue(query.trim().toLocaleLowerCase());

  // The real corpus is ~27k nodes. Build the text index only when Query publishes
  // a new graph; label toggles never reload the scene or rebuild this index.
  const searchIndex = useMemo(
    () =>
      payload.nodes.map((node) => ({
        node,
        text: `${node.id}\n${node.content ?? ""}\n${node.category ?? ""}`.toLocaleLowerCase(),
      })),
    [payload],
  );

  const matches = useMemo(
    () =>
      deferredQuery ? searchIndex.filter((item) => item.text.includes(deferredQuery)).map((item) => item.node) : [],
    [searchIndex, deferredQuery],
  );

  const matchIds = useMemo(() => matches.map((node) => node.id), [matches]);

  useEffect(() => {
    galaxy?.setMatches(matchIds);
  }, [galaxy, matchIds]);

  const nodeById = useMemo(() => new Map(payload.nodes.map((node) => [node.id, node])), [payload]);

  const selectedNode = selected?.kind === "node" ? nodeById.get(selected.id) : undefined;

  const connected = useMemo(() => {
    if (!selectedNode) {
      return [];
    }

    const relations = new Map<string, RawEdge>();

    for (const edge of payload.edges) {
      if (edge.from === selectedNode.id || edge.to === selectedNode.id) {
        const identity = JSON.stringify([edge.from, edge.to, edge.kind]);

        if (!relations.has(identity)) {
          relations.set(identity, edge);
        }
      }
    }

    return [...relations.values()];
  }, [payload, selectedNode]);

  const onReady = useCallback((next: Galaxy | null) => {
    galaxyRef.current = next;
    setGalaxy(next);
  }, []);

  const selectTarget = useCallback(
    (target: Target | null) => {
      manual.send({ type: "SELECT", target });
      setShowMatches(false);
      setShowLive(false);

      if (target?.kind === "node") {
        galaxyRef.current?.setAutoRotate(false);
        setAutoRotate(false);
      }
    },
    [manual],
  );

  const opts = useMemo(() => ({ onSelect: selectTarget }), [selectTarget]);

  const selectNode = (node: RawNode): void => selectTarget({ kind: "node", id: node.id });

  const latest = history[0];

  if (manualDefect !== null) {
    throw manualDefect;
  }

  if (liveDefect !== null) {
    throw liveDefect;
  }

  return (
    <main className="memory-app">
      <GalaxyStage opts={opts} onReady={onReady} />
      <div className="floating-controls">
        <section className="graph-brand graph-panel" aria-label="Memory graph">
          <h1>
            memory <span>by superaligned</span>
          </h1>
          <p>
            {payload.nodes.length.toLocaleString()} nodes <span aria-hidden="true">/</span>{" "}
            {payload.edges.length.toLocaleString()} links
          </p>
        </section>
        <section className="graph-search graph-panel" aria-label="Search and recall">
          <form
            onSubmit={(event) => {
              event.preventDefault();
              void form.handleSubmit();
            }}
            aria-label="Recall memories"
          >
            <form.Field name="prompt">
              {(field) => (
                <TextField
                  label="Search memories or recall"
                  hideLabel
                  type="search"
                  placeholder="Search memories or recall"
                  value={field.state.value}
                  onChange={(value) => {
                    field.handleChange(value);
                    setShowMatches(true);
                  }}
                  onBlur={field.handleBlur}
                  onFocus={() => setShowMatches(true)}
                  onKeyDown={(event) => {
                    if (event.key === "Escape") {
                      setShowMatches(false);
                    }
                  }}
                  autoComplete="off"
                  aria-describedby={showMatches && query.trim() ? "search-summary" : undefined}
                />
              )}
            </form.Field>
            <Button type="submit" variant="primary" size="sm" disabled={!query.trim()} aria-busy={manualBusy}>
              {manualBusy ? "Recalling…" : "Recall"}
            </Button>
          </form>
          {showMatches && query.trim() && (
            <section className="search-results graph-panel" aria-label="Local search results">
              <div className="panel-heading">
                <p id="search-summary" role="status">
                  {matches.length.toLocaleString()} local matches
                </p>
                <Button size="sm" variant="ghost" onClick={() => setShowMatches(false)}>
                  Close
                </Button>
              </div>
              {matches.length === 0 ? (
                <p className="muted search-empty">No local matches. Submit Recall to search memory context.</p>
              ) : (
                <ul>
                  {matches.slice(0, 6).map((node) => (
                    <li key={node.id}>
                      <button type="button" className="search-result" onClick={() => selectNode(node)}>
                        <span>{nodeTitle(node)}</span>
                        <small>
                          {node.kind}
                          {node.category ? ` / ${node.category}` : ""}
                        </small>
                      </button>
                    </li>
                  ))}
                </ul>
              )}
              {matches.length > 6 && (
                <p className="search-overflow muted">Showing the first 6 matches. Refine your search.</p>
              )}
            </section>
          )}
        </section>
        <section className="graph-actions graph-panel" aria-label="Graph controls">
          <Toolbar label="Graph view and live recalls">
            <Button size="sm" onClick={() => galaxy?.home()}>
              Fit / reset
            </Button>
            <Switch label="Auto rotate" checked={autoRotate} onChange={setAutoRotate} />
            <Switch label="Labels" checked={labelsVisible} onChange={setLabelsVisible} />
            <div className="live-control">
              <Switch
                label="Live recalls"
                hideLabel
                checked={liveEnabled}
                onChange={(enabled) => {
                  live.send({ type: enabled ? "RESUME" : "PAUSE" });

                  if (!enabled) {
                    manual.send({ type: "CLEAR_LIVE" });
                    void services.cancelLiveRequests(payload.namespace);
                  }
                }}
              />
              <Button
                size="sm"
                variant="ghost"
                aria-label={`Live recall details: ${liveError ? "recallLog unavailable" : liveStatus}`}
                aria-expanded={showLive}
                aria-controls="live-recall-details"
                title={liveError || liveStatus}
                onClick={() => {
                  setShowLive((value) => !value);
                  setShowMatches(false);
                }}
              >
                <Badge tone={liveError ? "danger" : liveEnabled ? "ok" : "neutral"} dot>
                  {liveError ? "Live error" : liveEnabled ? "Live" : "Paused"}
                </Badge>
              </Button>
            </div>
          </Toolbar>
          {liveError && (
            <span className="ui-visually-hidden" role="alert">
              Live recallLog: {liveError}. Retrying automatically.
            </span>
          )}
          {showLive && (
            <section id="live-recall-details" className="live-popover graph-panel" aria-label="Live agent recalls">
              <div className="panel-heading">
                <p role="status">{liveStatus}</p>
                <Button size="sm" variant="ghost" onClick={() => setShowLive(false)}>
                  Close
                </Button>
              </div>
              {liveError && <p className="error-text">Live recallLog: {liveError}. Retrying automatically.</p>}
              {latest && (
                <div className="live-latest">
                  <p className="live-attribution">
                    Token <strong>{latest.tokenId}</strong>
                    {latest.sessionKey ? (
                      <>
                        {" "}
                        / Session <strong>{latest.sessionKey}</strong>
                      </>
                    ) : (
                      " / Session not provided"
                    )}
                  </p>
                  <p className="live-prompt">
                    {latest.prompt?.trim() || `${latest.selectedIds.length} memories selected`}
                  </p>
                  <p className="muted">
                    {new Date(latest.at).toLocaleTimeString()} / {latest.walk?.length ?? 0} traversal steps
                  </p>
                </div>
              )}
              {history.length > 0 && (
                <section className="recent-recalls">
                  <h2>Recent recalls</h2>
                  <ul>
                    {history.map((entry) => (
                      <li key={recallLogId(entry)}>
                        <button
                          type="button"
                          onClick={() => {
                            manual.send({ type: "HISTORY", entry });
                            setShowLive(false);
                          }}
                        >
                          <span>{entry.prompt?.trim() || `${entry.selectedIds.length} memories`}</span>
                          <small>
                            {entry.tokenId} / {entry.sessionKey || "no session"} /{" "}
                            {new Date(entry.at).toLocaleTimeString()}
                          </small>
                        </button>
                      </li>
                    ))}
                  </ul>
                </section>
              )}
            </section>
          )}
        </section>
      </div>
      {notice}
      {payload.nodes.length === 0 && (
        <div className="graph-notice graph-panel" role="status">
          No memories in {payload.namespace} yet. New memories will appear when recalled.
        </div>
      )}
      {(selectedNode || inspector === "recall" || liveDetail) && (
        <aside
          className="memory-inspector graph-panel"
          aria-label={selectedNode ? "Memory inspector" : "Recall result"}
        >
          <div className="panel-heading">
            <h2>{selectedNode ? nodeTitle(selectedNode) : liveDetail ? "Agent recall" : "Recall result"}</h2>
            <Button size="sm" variant="ghost" onClick={() => manual.send({ type: "CLOSE" })}>
              Close
            </Button>
          </div>
          {selectedNode ? (
            <>
              <p className="memory-content">{selectedNode.content || "No text available."}</p>
              <dl>
                <dt>Kind</dt>
                <dd>{selectedNode.kind}</dd>
                {selectedNode.category && (
                  <>
                    <dt>Category</dt>
                    <dd>{selectedNode.category}</dd>
                  </>
                )}
                {selectedNode.created && (
                  <>
                    <dt>Created</dt>
                    <dd>{selectedNode.created}</dd>
                  </>
                )}
                <dt>Connections</dt>
                <dd>{connected.length}</dd>
              </dl>
              {connected.length > 0 && (
                <section className="related-nodes">
                  <h3>Related memories</h3>
                  <ul>
                    {connected.slice(0, 12).map((edge) => {
                      const id = edge.from === selectedNode.id ? edge.to : edge.from;
                      const node = nodeById.get(id);

                      return (
                        <li key={JSON.stringify([edge.from, edge.to, edge.kind])}>
                          <button type="button" onClick={() => node && selectNode(node)} disabled={!node}>
                            <span>{node ? nodeTitle(node) : id}</span>
                            <small>{edge.kind}</small>
                          </button>
                        </li>
                      );
                    })}
                  </ul>
                  {connected.length > 12 && (
                    <p className="muted">{connected.length - 12} more connections in the graph</p>
                  )}
                </section>
              )}
            </>
          ) : liveDetail ? (
            <>
              <p className="muted">
                Token {liveDetail.tokenId} / Session {liveDetail.sessionKey || "not provided"}
              </p>
              <p>
                {liveDetail.selectedIds.length} memories / {liveDetail.walk?.length ?? 0} traversal steps
              </p>
              {recallError && (
                <p className="error-text" role="alert">
                  {recallError}
                </p>
              )}
              <pre className="recall-context">
                {liveDetail.context || "This recallLog entry did not include context text."}
              </pre>
            </>
          ) : (
            <>
              {manualBusy && <p role="status">Recalling memories and tracing the graph…</p>}
              {recallError && (
                <p className="error-text" role="alert">
                  {recallError}. Submit Recall to try again.
                </p>
              )}
              {result && (
                <>
                  <div className="recall-summary">
                    <Badge tone="accent">{result.includedMemories.length} memories</Badge>
                    <span className="muted">{result.trace?.walk.length ?? 0} traversal steps</span>
                  </div>
                  {result.degraded && <p className="muted">Recall returned a degraded result.</p>}
                  {result.truncated && <p className="muted">Context was shortened to fit the recall budget.</p>}
                  <pre className="recall-context">{result.context || "No matching memory context was returned."}</pre>
                </>
              )}
            </>
          )}
        </aside>
      )}
    </main>
  );
}
