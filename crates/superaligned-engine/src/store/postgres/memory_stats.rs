use std::collections::BTreeMap;

use serde::Deserialize;

use super::client::Param;
use super::*;
use crate::store::port::{
    AgentReuseRow, CrossHarnessFlowRow, DailyReuseRow, GraphEventQuery, GraphEventRecord,
    GraphEventWrite, INJECTION_EVENT_KIND, InjectionAgeBuckets, InjectionMetrics, InjectionQuality,
    RecallEventRecord, RecentTransferRow, RetractionCandidateRow, ReuseMetricsAggregate,
    SessionInjectionQuality, StoredRecallEvent, USEFULNESS_EVENT_KIND, UsageField,
    utilization_rate,
};

const LOCK_RECORDS: &str = "select id from nodes \
where id = any($1) and revision_to is null and content is not null order by id collate \"C\" for update";

const BUMP_ACCESS: &str = "with bumps as (select * from unnest($1::text[], $2::bigint[]) as b(id, n)) \
insert into node_counters(node_id, access_count, last_accessed) select id, n, $3::text from bumps \
on conflict (node_id) do update set access_count = coalesce(node_counters.access_count, 0) + excluded.access_count, \
last_accessed = greatest(coalesce(node_counters.last_accessed, ''), excluded.last_accessed)";

const BUMP_RECURRENCE: &str = "insert into node_counters(node_id, recurrence_count, first_seen, last_seen) \
select id, 1, $2::text, $2::text from nodes where id = $1 and revision_to is null and content is not null for update \
on conflict (node_id) do update set recurrence_count = coalesce(node_counters.recurrence_count, 0) + 1, \
first_seen = coalesce(node_counters.first_seen, excluded.first_seen), \
last_seen = greatest(coalesce(node_counters.last_seen, ''), excluded.last_seen)";

const BUMP_RECURRENCES: &str = "with bumps as (select * from unnest($1::text[], $2::bigint[], $3::text[], $4::text[]) as b(id, n, first_at, last_at)), \
held as (select id from nodes where id = any($1) and revision_to is null and content is not null order by id collate \"C\" for update) \
insert into node_counters(node_id, recurrence_count, first_seen, last_seen) select b.id, b.n, b.first_at, b.last_at from bumps b join held h on h.id = b.id \
on conflict (node_id) do update set recurrence_count = coalesce(node_counters.recurrence_count, 0) + excluded.recurrence_count, \
first_seen = coalesce(node_counters.first_seen, excluded.first_seen), \
last_seen = greatest(coalesce(node_counters.last_seen, ''), excluded.last_seen)";

const BUMP_DELIVERED: &str = "with bumps as (select * from unnest($1::text[], $2::bigint[]) as b(id, n)) \
insert into node_counters(node_id, delivered_count) select id, n from bumps \
on conflict (node_id) do update set delivered_count = coalesce(node_counters.delivered_count, 0) + excluded.delivered_count";

const BUMP_JUDGED: &str = "with bumps as (select * from unnest($1::text[], $2::bigint[]) as b(id, n)) \
insert into node_counters(node_id, judged_count) select id, n from bumps \
on conflict (node_id) do update set judged_count = coalesce(node_counters.judged_count, 0) + excluded.judged_count";

const BUMP_USED: &str = "with bumps as (select * from unnest($1::text[], $2::bigint[]) as b(id, n)) \
insert into node_counters(node_id, used_count) select id, n from bumps \
on conflict (node_id) do update set used_count = coalesce(node_counters.used_count, 0) + excluded.used_count";

const BUMP_MISLEADING: &str = "with bumps as (select * from unnest($1::text[], $2::bigint[]) as b(id, n)) \
insert into node_counters(node_id, misleading_count) select id, n from bumps \
on conflict (node_id) do update set misleading_count = coalesce(node_counters.misleading_count, 0) + excluded.misleading_count";

const RETRACTION_CANDIDATES: &str = "select n.id, \
coalesce(nullif(left(btrim(coalesce(n.content, ''), E' \\t\\r\\n'), 512), ''), n.id), \
coalesce(c.delivered_count, 0)::bigint, \
coalesce(c.judged_count, 0)::bigint, \
coalesce(c.used_count, 0)::bigint, \
coalesce(c.misleading_count, 0)::bigint, \
nullif(btrim(n.properties->>'workspace'), '') \
from nodes n join node_counters c on c.node_id = n.id \
where n.revision_to is null and n.content is not null and n.invalid_at is null \
and coalesce(lower(btrim(n.properties->>'status')), '') not in ('archived', 'forgotten', 'retired', 'superseded') \
and coalesce(lower(btrim(n.properties->>'archived')), '') <> 'true' \
and coalesce(c.misleading_count, 0) >= $1 \
order by c.misleading_count desc, coalesce(c.delivered_count, 0) desc, n.id collate \"C\" asc";

const RETRACTION_CANDIDATES_WS: &str = "select n.id, \
coalesce(nullif(left(btrim(coalesce(n.content, ''), E' \\t\\r\\n'), 512), ''), n.id), \
coalesce(c.delivered_count, 0)::bigint, \
coalesce(c.judged_count, 0)::bigint, \
coalesce(c.used_count, 0)::bigint, \
coalesce(c.misleading_count, 0)::bigint, \
nullif(btrim(n.properties->>'workspace'), '') \
from nodes n join node_counters c on c.node_id = n.id \
where n.revision_to is null and n.content is not null and n.invalid_at is null \
and coalesce(lower(btrim(n.properties->>'status')), '') not in ('archived', 'forgotten', 'retired', 'superseded') \
and coalesce(lower(btrim(n.properties->>'archived')), '') <> 'true' \
and coalesce(c.misleading_count, 0) >= $1 \
and lower(btrim(coalesce(n.properties->>'workspace', ''))) = lower(btrim($2)) \
order by c.misleading_count desc, coalesce(c.delivered_count, 0) desc, n.id collate \"C\" asc";

fn preview_line(raw: &str) -> String {
    let first = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_else(|| raw.trim());
    let mut chars = first.chars();
    let head: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

const INSERT_RECALL_EVENT: &str = "insert into recall_events(at, actor, agent, session_key, workspace, memory_ids, playbook_ids, telemetry) \
values (coalesce(nullif($1, '')::timestamptz, now()), $2, $3, $4, $5, $6, $7, $8::text::jsonb)";

const PRUNE_RECALL_EVENTS: &str = "delete from recall_events where at < $1::text::timestamptz";

const INSERT_GRAPH_EVENT: &str = "insert into graph_events(at, kind, actor, agent, session_key, workspace, targets, payload) \
values (coalesce(nullif($1, '')::timestamptz, now()), $2, $3, $4, $5, $6, $7, $8::text::jsonb) \
returning id, to_char(at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'), \
kind, actor, agent, session_key, workspace, targets, payload::text";

const OWNER_ONLY_EVENT: &str = "session.usage";
const PRUNE_GRAPH_EVENTS: &str = "delete from graph_events where at < $1::text::timestamptz";

const PLAYBOOK_RECALL_AGENTS: &str = "select pb_id, array_agg(distinct btrim(re.agent) order by btrim(re.agent)) \
from recall_events re \
cross join lateral unnest(re.playbook_ids) as pb_id \
where cardinality(re.playbook_ids) > 0 and re.playbook_ids && $1::text[] and re.at >= $2::text::timestamptz \
and pb_id = any($1::text[]) \
and re.agent is not null and btrim(re.agent) <> '' \
group by pb_id";

const RECALL_EVENTS_SINCE: &str = "select id, to_char(at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'), \
actor, agent, session_key, workspace, memory_ids, playbook_ids \
from recall_events where at >= $1::text::timestamptz order by at desc, id desc";

const RECALL_EVENTS_SINCE_WS: &str = "select id, to_char(at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'), \
actor, agent, session_key, workspace, memory_ids, playbook_ids \
from recall_events where at >= $1::text::timestamptz and lower(btrim(coalesce(workspace, ''))) = lower(btrim($2)) \
order by at desc, id desc";

const REUSE_METRICS_TAIL: &str = ", \
mem_pairs as (\
select unnest(ev.memory_ids) as item_id, ev.day_key, ev.to_agent, ev.to_agent_l from ev\
), \
pb_pairs as (\
select item_id, day_key, to_agent, to_agent_l from (\
select unnest(ev.playbook_ids) as item_id, ev.memory_ids, ev.day_key, ev.to_agent, ev.to_agent_l \
from ev where ev.pb_cnt > 0 and ev.to_agent is not null\
) p where not (p.item_id = any(p.memory_ids))\
), \
uniq_mems as (\
select item_id, bool_or(to_agent is not null) as has_agent from mem_pairs group by item_id\
), \
uniq_pbs as (\
select item_id from pb_pairs group by item_id\
), \
uniq_transfer_nodes as (\
select item_id from uniq_mems where has_agent \
union \
select item_id from uniq_pbs\
), \
open_agents as (\
select n.id, coalesce(\
nullif(btrim(n.provenance->>'agent'), ''), \
nullif(btrim(n.properties->>'agent'), ''), \
nullif(btrim(n.properties->>'last_agent'), ''), \
nullif(btrim(n.properties->>'created_by'), ''), \
nullif(btrim(n.properties->>'createdBy'), ''), \
nullif(btrim(n.provenance->>'created_by'), ''), \
nullif(btrim(n.provenance->>'createdBy'), '')\
) as from_agent \
from nodes n join uniq_transfer_nodes u on u.item_id = n.id where n.revision_to is null\
), \
missing_open as (\
select u.item_id from uniq_transfer_nodes u \
where not exists (select 1 from open_agents oa where oa.id = u.item_id)\
), \
closed_agents as (\
select mo.item_id as id, nd.from_agent from missing_open mo \
join lateral (\
select coalesce(\
nullif(btrim(n.provenance->>'agent'), ''), \
nullif(btrim(n.properties->>'agent'), ''), \
nullif(btrim(n.properties->>'last_agent'), ''), \
nullif(btrim(n.properties->>'created_by'), ''), \
nullif(btrim(n.properties->>'createdBy'), ''), \
nullif(btrim(n.provenance->>'created_by'), ''), \
nullif(btrim(n.provenance->>'createdBy'), '')\
) as from_agent \
from nodes n where n.id = mo.item_id order by n.revision_from desc limit 1\
) nd on nd.from_agent is not null\
), \
node_agents as (\
select id, from_agent, lower(from_agent) as from_agent_l from open_agents where from_agent is not null \
union all \
select id, from_agent, lower(from_agent) as from_agent_l from closed_agents\
), \
flow_day as (\
select from_agent, to_agent, day_key, sum(cnt)::bigint as cnt from (\
select na.from_agent, mp.to_agent, mp.day_key, count(*)::bigint as cnt \
from mem_pairs mp join node_agents na on na.id = mp.item_id \
where mp.to_agent_l is not null and na.from_agent_l <> mp.to_agent_l \
group by 1, 2, 3 \
union all \
select na.from_agent, pp.to_agent, pp.day_key, count(*)::bigint as cnt \
from pb_pairs pp join node_agents na on na.id = pp.item_id \
where na.from_agent_l <> pp.to_agent_l \
group by 1, 2, 3\
) f group by 1, 2, 3\
), \
by_agent_rows as (\
select coalesce(to_agent, 'unknown') as agent, count(*)::bigint as recalls, \
coalesce(sum(mem_cnt), 0)::bigint as memories_delivered, \
coalesce(sum(pb_cnt), 0)::bigint as playbook_recalls \
from ev group by 1\
), \
flow_rows as (\
select from_agent, to_agent, sum(cnt)::bigint as cnt \
from flow_day group by 1, 2\
), \
daily_ev as (\
select day_key, count(*)::bigint as recalls, coalesce(sum(pb_cnt), 0)::bigint as playbook_recalls \
from ev group by day_key\
), \
daily_xh as (\
select day_key, sum(cnt)::bigint as cross_harness_reuses \
from flow_day group by day_key\
), \
daily_rows as (\
select to_char(d.day_key, 'YYYY-MM-DD') as date, d.recalls, \
coalesce(x.cross_harness_reuses, 0)::bigint as cross_harness_reuses, d.playbook_recalls \
from daily_ev d left join daily_xh x on x.day_key = d.day_key\
), \
top_transfers as (\
select re.at, re.id as ev_id, m.ord, m.item_id as mem_id, re.workspace as ev_workspace, \
na.from_agent, btrim(re.agent) as to_agent, re.actor \
from recall_events re \
cross join lateral (\
select u.item_id, min(u.ord) as ord \
from unnest(re.playbook_ids || re.memory_ids) with ordinality as u(item_id, ord) \
group by u.item_id\
) m \
join node_agents na on na.id = m.item_id \
where re.at >= $1::text::timestamptz $WS_PRED$ \
and re.agent is not null and btrim(re.agent) <> '' \
and na.from_agent_l <> lower(btrim(re.agent)) \
and exists (select 1 from flow_day) \
order by re.at desc, re.id desc, m.ord asc \
limit $LIMIT_PARAM$\
), \
recent_rows as (\
select tt.at as at_ts, tt.ev_id, tt.ord, \
to_char(tt.at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') as at, \
tt.mem_id, nd.content_snippet, nd.fallback_label, nd.node_type, \
coalesce(nd.node_workspace, tt.ev_workspace) as workspace, \
tt.from_agent, tt.to_agent, tt.actor \
from top_transfers tt \
join lateral (\
select n.type as node_type, \
nullif(left(btrim(coalesce(n.content, ''), E' \\t\\r\\n'), 512), '') as content_snippet, \
coalesce(\
nullif(btrim(n.properties->>'name'), ''), \
nullif(btrim(n.properties->>'title'), ''), \
nullif(btrim(n.properties->>'subject'), ''), \
nullif(btrim(n.properties->>'label'), ''), \
n.id\
) as fallback_label, \
nullif(btrim(n.properties->>'workspace'), '') as node_workspace \
from nodes n where n.id = tt.mem_id \
order by (n.revision_to is null) desc, n.revision_from desc limit 1\
) nd on true\
) \
select \
coalesce((select sum(recalls)::bigint from by_agent_rows), 0), \
coalesce((select sum(memories_delivered)::bigint from by_agent_rows), 0), \
(select count(*)::bigint from uniq_mems), \
coalesce((select sum(cnt)::bigint from flow_rows), 0), \
coalesce((select sum(playbook_recalls)::bigint from by_agent_rows), 0), \
coalesce((select jsonb_agg(jsonb_build_object('agent', agent, 'recalls', recalls, 'memories_delivered', memories_delivered, 'playbook_recalls', playbook_recalls) order by recalls desc, agent collate \"C\" asc) from by_agent_rows), '[]'::jsonb)::text, \
coalesce((select jsonb_agg(jsonb_build_object('from_agent', from_agent, 'to_agent', to_agent, 'count', cnt) order by cnt desc, from_agent collate \"C\" asc, to_agent collate \"C\" asc) from flow_rows), '[]'::jsonb)::text, \
coalesce((select jsonb_agg(jsonb_build_object('date', date, 'recalls', recalls, 'cross_harness_reuses', cross_harness_reuses, 'playbook_recalls', playbook_recalls) order by date collate \"C\" asc) from daily_rows), '[]'::jsonb)::text, \
coalesce((select jsonb_agg(jsonb_build_object('at', at, 'memory_id', mem_id, 'content_snippet', content_snippet, 'fallback_label', fallback_label, 'node_type', node_type, 'workspace', workspace, 'from_agent', from_agent, 'to_agent', to_agent, 'actor', actor) order by at_ts desc, ev_id desc, ord asc) from recent_rows), '[]'::jsonb)::text";

const INJECTION_METRICS_TAIL: &str = "), \
items as (\
select ev.id, ev.at, ev.sk, it->>'id' as item_id, it->>'kind' as item_kind from ev \
cross join lateral jsonb_array_elements(\
case when jsonb_typeof(ev.payload->'items') = 'array' then ev.payload->'items' else '[]'::jsonb end\
) it where it->>'id' is not null\
), \
ranked as (\
select row_number() over (partition by sk, item_id order by at, id) as rn from items\
) \
select \
(select count(*)::bigint from ev), \
(select count(*)::bigint from items where item_kind = 'memory'), \
(select count(*)::bigint from items where item_kind = 'playbook'), \
(select count(*)::bigint from items where item_kind = 'curator'), \
(select count(*)::bigint from items), \
(select count(*)::bigint from ranked where rn > 1), \
coalesce((select percentile_disc(0.5) within group (order by tokens) from ev), 0)::bigint, \
coalesce((select percentile_disc(0.95) within group (order by tokens) from ev), 0)::bigint, \
(select percentile_disc(0.50) within group (order by recall_ms) from ev where recall_ms is not null)::double precision, \
(select percentile_disc(0.95) within group (order by recall_ms) from ev where recall_ms is not null)::double precision";

fn injection_sql(with_ws: bool) -> String {
    let ws_pred = if with_ws {
        "and lower(btrim(coalesce(ge.workspace, ''))) = lower(btrim($3))"
    } else {
        ""
    };
    format!(
        "with ev as (\
        select ge.id, ge.at, ge.payload, \
        coalesce(nullif(btrim(ge.session_key), ''), 'event:' || ge.id::text) as sk, \
        case when jsonb_typeof(ge.payload->'tokensInjected') = 'number' \
        then (ge.payload->>'tokensInjected')::numeric::bigint else 0 end as tokens, \
        case when jsonb_typeof(ge.payload->'recallMs') = 'number' \
        then (ge.payload->>'recallMs')::double precision end as recall_ms \
        from graph_events ge \
        where ge.kind = $1 and ge.at >= $2::text::timestamptz \
        and coalesce(ge.payload->>'holdout', '') <> 'true' {ws_pred}\
        {INJECTION_METRICS_TAIL}"
    )
}

const INJECTION_QUALITY_TAIL: &str = "), \
items as (\
select ev.id as ev_id, ev.at, ev.sk, ev.agent, ev.hook, x.ord, x.it->>'id' as item_id, \
coalesce(x.it->>'kind', 'memory') as item_kind from ev \
cross join lateral jsonb_array_elements(\
case when jsonb_typeof(ev.payload->'items') = 'array' then ev.payload->'items' else '[]'::jsonb end\
) with ordinality as x(it, ord) where x.it->>'id' is not null\
), \
srcs as (\
select i.ev_id, i.ord, btrim(s.src) as src from items i \
cross join lateral unnest(\
case when i.item_kind = 'curator' and i.item_id like 'curated:%' \
then string_to_array(substr(i.item_id, 9), ',') else array[i.item_id] end\
) as s(src) where btrim(s.src) <> ''\
), \
resolved as (\
select s.ev_id, s.ord, nd.node_type, nd.thread, nd.created from srcs s \
join lateral (\
select n.type as node_type, \
coalesce(nullif(btrim(n.properties->>'threadId'), ''), nullif(btrim(n.properties->>'sessionKey'), '')) as thread, \
case when n.properties->>'created' ~ '^\\d{4}-\\d{2}-\\d{2}T' then (n.properties->>'created')::timestamptz end as created \
from nodes n where n.id = s.src \
order by (n.revision_to is null) desc, n.revision_from desc limit 1\
) nd on true\
), \
per_item as (\
select i.sk, i.agent, i.hook, i.item_kind, i.at, \
coalesce(bool_or(r.thread = i.sk), false) as echo, \
coalesce(bool_or(r.node_type in ('principle', 'preference', 'correction')), false) as binding, \
max(r.created) as created, min(r.node_type) as node_type \
from items i left join resolved r on r.ev_id = i.ev_id and r.ord = i.ord \
group by i.ev_id, i.ord, i.sk, i.agent, i.hook, i.item_kind, i.at\
), \
labeled as (\
select sk, agent, echo, binding and hook = 'PostToolUse' as late, \
case item_kind when 'playbook' then 'playbook' when 'curator' then 'curated' \
else coalesce(nullif(node_type, ''), 'unknown') end as kind, \
case when created is null then 'unknown' \
when at - created < interval '1 hour' then 'under1h' \
when at - created < interval '1 day' then 'under1d' \
when at - created < interval '7 days' then 'under7d' \
when at - created < interval '30 days' then 'under30d' \
else 'older' end as age \
from per_item\
), \
counts as (\
select sk, agent, count(*)::bigint as items, \
count(*) filter (where echo)::bigint as echo, \
count(*) filter (where late)::bigint as late, \
count(*) filter (where age = 'under1h')::bigint as under1h, \
count(*) filter (where age = 'under1d')::bigint as under1d, \
count(*) filter (where age = 'under7d')::bigint as under7d, \
count(*) filter (where age = 'under30d')::bigint as under30d, \
count(*) filter (where age = 'older')::bigint as older, \
count(*) filter (where age = 'unknown')::bigint as unknown \
from labeled group by 1, 2\
), \
kinds as (\
select sk, agent, jsonb_object_agg(kind, n) as kinds from (\
select sk, agent, kind, count(*)::bigint as n from labeled group by 1, 2, 3\
) k group by 1, 2\
), \
usefulness_ev as (\
select coalesce(nullif(btrim(ge.session_key), ''), 'event:' || ge.id::text) as sk, \
coalesce(nullif(btrim(ge.agent), ''), 'unknown') as agent, \
case when jsonb_typeof(ge.payload->'used') = 'number' then (ge.payload->>'used')::numeric::bigint else 0 end as used_n, \
case when jsonb_typeof(ge.payload->'unused') = 'number' then (ge.payload->>'unused')::numeric::bigint else 0 end as unused_n, \
case when jsonb_typeof(ge.payload->'misleading') = 'number' then (ge.payload->>'misleading')::numeric::bigint else 0 end as misleading_n, \
ge.payload->'items' as items_arr \
from graph_events ge \
where ge.kind = $2 and ge.at >= $3::text::timestamptz $WS_PRED$\
), \
usefulness_row as (\
select ue.sk, ue.agent, \
case when jsonb_typeof(ue.items_arr) = 'array' and jsonb_array_length(ue.items_arr) > 0 then \
(select count(*)::bigint from jsonb_array_elements(ue.items_arr) it where it->>'verdict' = 'used') \
else ue.used_n end as used_cnt, \
case when jsonb_typeof(ue.items_arr) = 'array' and jsonb_array_length(ue.items_arr) > 0 then \
(select count(*)::bigint from jsonb_array_elements(ue.items_arr) it where it->>'verdict' = 'misleading') \
else ue.misleading_n end as misleading_cnt, \
case when jsonb_typeof(ue.items_arr) = 'array' and jsonb_array_length(ue.items_arr) > 0 then \
(select count(*)::bigint from jsonb_array_elements(ue.items_arr) it where it->>'verdict' in ('used', 'unused', 'misleading')) \
else ue.used_n + ue.unused_n + ue.misleading_n end as judged_cnt \
from usefulness_ev ue\
), \
usefulness as (\
select sk, agent, \
coalesce(sum(used_cnt), 0)::bigint as used, \
coalesce(sum(judged_cnt), 0)::bigint as judged, \
coalesce(sum(misleading_cnt), 0)::bigint as misleading \
from usefulness_row group by 1, 2\
), \
latency as (\
select sk, agent, \
percentile_disc(0.50) within group (order by recall_ms)::double precision as p50, \
percentile_disc(0.95) within group (order by recall_ms)::double precision as p95, \
array_agg(recall_ms order by recall_ms) as samples \
from (\
select ev.sk, ev.agent, \
case when jsonb_typeof(ev.payload->'recallMs') = 'number' \
then (ev.payload->>'recallMs')::double precision end as recall_ms \
from ev\
) lat \
where recall_ms is not null \
group by 1, 2\
) \
select c.sk, c.agent, c.items, c.echo, c.late, \
c.under1h, c.under1d, c.under7d, c.under30d, c.older, c.unknown, \
k.kinds::text, \
coalesce(u.used, 0)::bigint, \
coalesce(u.judged, 0)::bigint, \
coalesce(u.misleading, 0)::bigint, \
lat.p50, \
lat.p95, \
lat.samples \
from counts c \
left join kinds k on k.sk = c.sk and k.agent = c.agent \
left join usefulness u on u.sk = c.sk and u.agent = c.agent \
left join latency lat on lat.sk = c.sk and lat.agent = c.agent \
order by c.items desc, c.sk collate \"C\" asc, c.agent collate \"C\" asc";

fn injection_quality_sql(with_ws: bool) -> String {
    let ws_pred = if with_ws {
        "and lower(btrim(coalesce(ge.workspace, ''))) = lower(btrim($4))"
    } else {
        ""
    };
    let tail = INJECTION_QUALITY_TAIL.replace("$WS_PRED$", ws_pred);
    format!(
        "with ev as (\
        select ge.id, ge.at, ge.payload, \
        coalesce(nullif(btrim(ge.session_key), ''), 'event:' || ge.id::text) as sk, \
        coalesce(nullif(btrim(ge.agent), ''), 'unknown') as agent, \
        coalesce(ge.payload->>'hookEvent', '') as hook \
        from graph_events ge \
        where ge.kind = $1 and ge.at >= $3::text::timestamptz \
        and coalesce(ge.payload->>'holdout', '') <> 'true' {ws_pred}\
        {tail}"
    )
}

#[derive(Deserialize)]
struct RawAgentReuse {
    agent: String,
    recalls: usize,
    memories_delivered: usize,
    playbook_recalls: usize,
}

#[derive(Deserialize)]
struct RawFlow {
    from_agent: String,
    to_agent: String,
    count: usize,
}

#[derive(Deserialize)]
struct RawDaily {
    date: String,
    recalls: usize,
    cross_harness_reuses: usize,
    playbook_recalls: usize,
}

#[derive(Deserialize)]
struct RawTransfer {
    at: String,
    memory_id: String,
    content_snippet: Option<String>,
    fallback_label: String,
    node_type: String,
    workspace: Option<String>,
    from_agent: String,
    to_agent: String,
    actor: String,
}

fn reuse_sql(with_ws: bool, skip_flows: bool) -> String {
    let (memories, playbooks) = if skip_flows {
        ("'{}'::text[]", "'{}'::text[]")
    } else {
        ("re.memory_ids", "re.playbook_ids")
    };
    let ws_pred = if with_ws {
        "and lower(btrim(coalesce(re.workspace, ''))) = lower(btrim($2))"
    } else {
        ""
    };
    let head = format!(
        "with ev as (\
        select nullif(btrim(re.agent), '') as to_agent, \
        lower(nullif(btrim(re.agent), '')) as to_agent_l, \
        {memories} as memory_ids, \
        {playbooks} as playbook_ids, \
        cardinality(re.memory_ids) as mem_cnt, \
        cardinality(re.playbook_ids) as pb_cnt, \
        (re.at at time zone 'UTC')::date as day_key \
        from recall_events re \
        where re.at >= $1::text::timestamptz {ws_pred}\
        )"
    );
    let limit_param = if with_ws { "$3" } else { "$2" };
    let tail = REUSE_METRICS_TAIL
        .replace("$WS_PRED$", ws_pred)
        .replace("$LIMIT_PARAM$", limit_param);
    format!("{head}{tail}")
}

impl Backend {
    pub(super) async fn record_access_batch(
        &self,
        ids: &[String],
        at_iso: &str,
    ) -> Result<(), StoreError> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut multiplicities = std::collections::BTreeMap::<String, i64>::new();
        for id in ids {
            *multiplicities.entry(id.clone()).or_default() += 1;
        }
        let ids: Vec<&String> = multiplicities.keys().collect();
        self.transaction_result(|| async {
            let client = self.active_client()?;
            let locked = client
                .query(LOCK_RECORDS, &[&ids])
                .await
                .map_err(store_error)?;
            let found: Vec<String> = locked.iter().map(|r| r.get::<_, String>(0)).collect();
            let increments: Vec<i64> = found.iter().map(|id| multiplicities[id]).collect();
            client
                .execute(BUMP_ACCESS, &[&found, &increments, &at_iso])
                .await
                .map_err(store_error)?;
            Ok(())
        })
        .await
    }

    pub(super) async fn bump_recurrences(
        &self,
        seen: &[(String, String)],
    ) -> Result<(), StoreError> {
        if seen.is_empty() {
            return Ok(());
        }
        let mut bumps: BTreeMap<&str, (i64, &str, &str)> = BTreeMap::new();
        for (id, at) in seen {
            let (n, _, last) = bumps.entry(id).or_insert((0, at, at));
            *n += 1;
            *last = (*last).max(at);
        }
        let ids: Vec<&str> = bumps.keys().copied().collect();
        let counts: Vec<i64> = bumps.values().map(|(n, _, _)| *n).collect();
        let first: Vec<&str> = bumps.values().map(|(_, at, _)| *at).collect();
        let last: Vec<&str> = bumps.values().map(|(_, _, at)| *at).collect();
        self.active_client()?
            .execute(BUMP_RECURRENCES, &[&ids, &counts, &first, &last])
            .await
            .map_err(store_error)?;
        Ok(())
    }

    pub(super) async fn record_recurrence(&self, id: &str, at_iso: &str) -> Result<(), StoreError> {
        if self.staging() {
            self.stage_recurrence(id, at_iso);
            return Ok(());
        }
        self.transaction_result(|| async {
            self.active_client()?
                .execute(BUMP_RECURRENCE, &[&id, &at_iso])
                .await
                .map_err(store_error)?;
            Ok(())
        })
        .await
    }

    pub(super) async fn bump_usage(
        &self,
        ids: &[String],
        field: UsageField,
    ) -> Result<(), StoreError> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut multiplicities = std::collections::BTreeMap::<String, i64>::new();
        for id in ids {
            let trimmed = id.trim();
            if !trimmed.is_empty() {
                *multiplicities.entry(trimmed.to_owned()).or_default() += 1;
            }
        }
        if multiplicities.is_empty() {
            return Ok(());
        }
        let lookup: Vec<&String> = multiplicities.keys().collect();
        let sql = match field {
            UsageField::Delivered => BUMP_DELIVERED,
            UsageField::Judged => BUMP_JUDGED,
            UsageField::Used => BUMP_USED,
            UsageField::Misleading => BUMP_MISLEADING,
        };
        self.transaction_result(|| async {
            let client = self.active_client()?;
            let locked = client
                .query(LOCK_RECORDS, &[&lookup])
                .await
                .map_err(store_error)?;
            let found: Vec<String> = locked.iter().map(|r| r.get::<_, String>(0)).collect();
            if found.is_empty() {
                return Ok(());
            }
            let increments: Vec<i64> = found.iter().map(|id| multiplicities[id]).collect();
            client
                .execute(sql, &[&found, &increments])
                .await
                .map_err(store_error)?;
            Ok(())
        })
        .await
    }

    pub(super) async fn retraction_candidates(
        &self,
        min_misleading: i64,
        workspace: Option<&str>,
    ) -> Result<Vec<RetractionCandidateRow>, StoreError> {
        let client = self.work_client().await?;
        let trimmed_ws = workspace.map(str::trim).filter(|s| !s.is_empty());
        let rows = match trimmed_ws {
            Some(ws) => {
                client
                    .client()
                    .query(RETRACTION_CANDIDATES_WS, &[&min_misleading, &ws])
                    .await
            }
            None => {
                client
                    .client()
                    .query(RETRACTION_CANDIDATES, &[&min_misleading])
                    .await
            }
        }
        .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| {
                let raw_preview: String = row.get(1);
                RetractionCandidateRow {
                    id: row.get(0),
                    content_preview: preview_line(&raw_preview),
                    delivered: row.get(2),
                    judged: row.get(3),
                    used: row.get(4),
                    misleading: row.get(5),
                    workspace: row.get(6),
                }
            })
            .collect())
    }

    pub(super) async fn record_recall_event(
        &self,
        event: &RecallEventRecord,
    ) -> Result<(), StoreError> {
        let telemetry = event.telemetry.as_ref().map(Value::to_string);
        self.transaction_result(|| async {
            self.active_client()?
                .execute(
                    INSERT_RECALL_EVENT,
                    &[
                        &event.at_iso,
                        &event.actor,
                        &event.agent,
                        &event.session_key,
                        &event.workspace,
                        &event.memory_ids,
                        &event.playbook_ids,
                        &telemetry,
                    ],
                )
                .await
                .map_err(store_error)?;
            Ok(())
        })
        .await
    }

    pub(super) async fn prune_recall_events(
        &self,
        older_than_iso: &str,
    ) -> Result<u64, StoreError> {
        self.transaction_result(|| async {
            self.active_client()?
                .execute(PRUNE_RECALL_EVENTS, &[&older_than_iso])
                .await
                .map_err(store_error)
        })
        .await
    }

    pub(super) async fn playbook_recall_agents(
        &self,
        playbook_ids: &[String],
        since_iso: &str,
    ) -> Result<BTreeMap<String, Vec<String>>, StoreError> {
        if playbook_ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let rows = self
            .work_client()
            .await?
            .client()
            .query(PLAYBOOK_RECALL_AGENTS, &[&playbook_ids, &since_iso])
            .await
            .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| (row.get::<_, String>(0), row.get::<_, Vec<String>>(1)))
            .collect())
    }

    pub(super) async fn reuse_metrics(
        &self,
        since_iso: &str,
        workspace: Option<&str>,
        limit: usize,
        skip_flows: bool,
    ) -> Result<ReuseMetricsAggregate, StoreError> {
        let client = self.work_client().await?;
        let trimmed_ws = workspace.map(str::trim).filter(|s| !s.is_empty());
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let row = match trimmed_ws {
            Some(ws) => {
                let sql = reuse_sql(true, skip_flows);
                client
                    .client()
                    .query_one(&sql, &[&since_iso, &ws, &limit_i64])
                    .await
            }
            None => {
                let sql = reuse_sql(false, skip_flows);
                client
                    .client()
                    .query_one(&sql, &[&since_iso, &limit_i64])
                    .await
            }
        }
        .map_err(store_error)?;

        let to_usize = |col: usize| usize::try_from(row.get::<_, i64>(col)).unwrap_or(0);
        let parse_err = |e: serde_json::Error| StoreError::message(e.to_string());
        let raw_agents: Vec<RawAgentReuse> =
            serde_json::from_str(&row.get::<_, String>(5)).map_err(parse_err)?;
        let raw_flows: Vec<RawFlow> =
            serde_json::from_str(&row.get::<_, String>(6)).map_err(parse_err)?;
        let raw_daily: Vec<RawDaily> =
            serde_json::from_str(&row.get::<_, String>(7)).map_err(parse_err)?;
        let raw_transfers: Vec<RawTransfer> =
            serde_json::from_str(&row.get::<_, String>(8)).map_err(parse_err)?;

        Ok(ReuseMetricsAggregate {
            recalls: to_usize(0),
            memories_delivered: to_usize(1),
            unique_memories_recalled: to_usize(2),
            cross_harness_reuses: to_usize(3),
            playbook_recalls: to_usize(4),
            by_agent: raw_agents
                .into_iter()
                .map(|a| AgentReuseRow {
                    agent: a.agent,
                    recalls: a.recalls,
                    memories_delivered: a.memories_delivered,
                    playbook_recalls: a.playbook_recalls,
                })
                .collect(),
            cross_harness_flows: raw_flows
                .into_iter()
                .map(|f| CrossHarnessFlowRow {
                    from_agent: f.from_agent,
                    to_agent: f.to_agent,
                    count: f.count,
                })
                .collect(),
            daily: raw_daily
                .into_iter()
                .map(|d| DailyReuseRow {
                    date: d.date,
                    recalls: d.recalls,
                    cross_harness_reuses: d.cross_harness_reuses,
                    playbook_recalls: d.playbook_recalls,
                })
                .collect(),
            recent_transfers: raw_transfers
                .into_iter()
                .map(|t| RecentTransferRow {
                    at: t.at,
                    memory_id: t.memory_id,
                    content_snippet: t.content_snippet,
                    fallback_label: t.fallback_label,
                    node_type: t.node_type,
                    workspace: t.workspace,
                    from_agent: t.from_agent,
                    to_agent: t.to_agent,
                    actor: t.actor,
                })
                .collect(),
        })
    }

    pub(super) async fn recall_events_since(
        &self,
        since_iso: &str,
        workspace: Option<&str>,
    ) -> Result<Vec<StoredRecallEvent>, StoreError> {
        let client = self.work_client().await?;
        let trimmed_ws = workspace.map(str::trim).filter(|s| !s.is_empty());
        let rows = match trimmed_ws {
            Some(ws) => {
                client
                    .client()
                    .query(RECALL_EVENTS_SINCE_WS, &[&since_iso, &ws])
                    .await
            }
            None => {
                client
                    .client()
                    .query(RECALL_EVENTS_SINCE, &[&since_iso])
                    .await
            }
        }
        .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| StoredRecallEvent {
                id: row.get(0),
                at: row.get(1),
                actor: row.get(2),
                agent: row.get(3),
                session_key: row.get(4),
                workspace: row.get(5),
                memory_ids: row.get(6),
                playbook_ids: row.get(7),
            })
            .collect())
    }

    pub(super) async fn injection_metrics(
        &self,
        since_iso: &str,
        workspace: Option<&str>,
    ) -> Result<InjectionMetrics, StoreError> {
        let client = self.work_client().await?;
        let trimmed_ws = workspace.map(str::trim).filter(|s| !s.is_empty());
        let row = match trimmed_ws {
            Some(ws) => {
                client
                    .client()
                    .query_one(
                        &injection_sql(true),
                        &[&INJECTION_EVENT_KIND, &since_iso, &ws],
                    )
                    .await
            }
            None => {
                client
                    .client()
                    .query_one(&injection_sql(false), &[&INJECTION_EVENT_KIND, &since_iso])
                    .await
            }
        }
        .map_err(store_error)?;
        let to_usize = |col: usize| usize::try_from(row.get::<_, i64>(col)).unwrap_or(0);
        Ok(InjectionMetrics {
            injections: to_usize(0),
            memories_injected: to_usize(1),
            playbooks_injected: to_usize(2),
            curated_injected: to_usize(3),
            items_injected: to_usize(4),
            in_session_repeats: to_usize(5),
            tokens_p50: to_usize(6),
            tokens_p95: to_usize(7),
            recall_ms_p50: row.get(8),
            recall_ms_p95: row.get(9),
        })
    }

    pub(super) async fn injection_quality(
        &self,
        since_iso: &str,
        workspace: Option<&str>,
    ) -> Result<Vec<SessionInjectionQuality>, StoreError> {
        let client = self.work_client().await?;
        let rows = match workspace.map(str::trim).filter(|s| !s.is_empty()) {
            Some(ws) => {
                client
                    .client()
                    .query(
                        &injection_quality_sql(true),
                        &[
                            &INJECTION_EVENT_KIND,
                            &USEFULNESS_EVENT_KIND,
                            &since_iso,
                            &ws,
                        ],
                    )
                    .await
            }
            None => {
                client
                    .client()
                    .query(
                        &injection_quality_sql(false),
                        &[&INJECTION_EVENT_KIND, &USEFULNESS_EVENT_KIND, &since_iso],
                    )
                    .await
            }
        }
        .map_err(store_error)?;
        rows.iter()
            .map(|row| {
                let n = |col: usize| usize::try_from(row.get::<_, i64>(col)).unwrap_or(0);
                let kinds: Option<String> = row.get(11);
                let kinds = match kinds {
                    Some(raw) => serde_json::from_str(&raw).map_err(|e| {
                        StoreError::message(format!("injection quality kinds: {e}"))
                    })?,
                    None => BTreeMap::new(),
                };
                let used = n(12);
                let judged = n(13);
                let misleading = n(14);
                let recall_ms_p50: Option<f64> = row.get(15);
                let recall_ms_p95: Option<f64> = row.get(16);
                let recall_ms_samples: Vec<f64> =
                    row.get::<_, Option<Vec<f64>>>(17).unwrap_or_default();
                Ok(SessionInjectionQuality {
                    session_key: row.get(0),
                    agent: row.get(1),
                    quality: InjectionQuality {
                        sessions: 1,
                        items: n(2),
                        echo: n(3),
                        late: n(4),
                        used,
                        judged,
                        misleading,
                        utilization: utilization_rate(used, judged),
                        recall_ms_p50,
                        recall_ms_p95,
                        age: InjectionAgeBuckets {
                            under_1h: n(5),
                            under_1d: n(6),
                            under_7d: n(7),
                            under_30d: n(8),
                            older: n(9),
                            unknown: n(10),
                        },
                        kinds,
                    },
                    recall_ms_samples,
                })
            })
            .collect()
    }

    pub(super) async fn record_graph_event(
        &self,
        event: &GraphEventWrite,
    ) -> Result<GraphEventRecord, StoreError> {
        let payload_str = serde_json::to_string(&event.payload)
            .map_err(|e| StoreError::message(e.to_string()))?;
        self.transaction_result(|| async {
            let row = self
                .active_client()?
                .query_one(
                    INSERT_GRAPH_EVENT,
                    &[
                        &event.at_iso,
                        &event.kind,
                        &event.actor,
                        &event.agent,
                        &event.session_key,
                        &event.workspace,
                        &event.targets,
                        &payload_str,
                    ],
                )
                .await
                .map_err(store_error)?;
            let raw_payload: String = row.get(8);
            let payload: Value =
                serde_json::from_str(&raw_payload).unwrap_or_else(|_| serde_json::json!({}));
            Ok(GraphEventRecord {
                id: row.get(0),
                at: row.get(1),
                kind: row.get(2),
                actor: row.get(3),
                agent: row.get(4),
                session_key: row.get(5),
                workspace: row.get(6),
                targets: row.get(7),
                payload,
            })
        })
        .await
    }

    pub(super) async fn list_graph_events(
        &self,
        query: &GraphEventQuery,
    ) -> Result<Vec<GraphEventRecord>, StoreError> {
        let client = self.work_client().await?;
        let mut sql = String::from(
            "select id, to_char(at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'), \
             kind, actor, agent, session_key, workspace, targets, payload::text \
             from graph_events where id > $1 and (kind <> $2 or actor = $3)",
        );
        let mut params: Vec<&dyn Param> = vec![&query.after_id, &OWNER_ONLY_EVENT, &query.reader];
        if let Some(since) = &query.since {
            params.push(since);
            sql.push_str(&format!(
                " and at >= to_timestamp(${} / 1000)",
                params.len()
            ));
        }
        let kinds = &query.kinds;
        if !kinds.is_empty() {
            params.push(kinds);
            sql.push_str(&format!(" and kind = any(${}::text[])", params.len()));
        }
        let ws_trimmed = query
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(ref ws) = ws_trimmed {
            params.push(ws);
            sql.push_str(&format!(
                " and lower(btrim(coalesce(workspace, ''))) = lower(btrim(${}))",
                params.len()
            ));
        }
        let target_trimmed = query
            .target_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(ref target) = target_trimmed {
            params.push(target);
            sql.push_str(&format!(" and ${} = any(targets)", params.len()));
        }
        let limit_i64 = i64::try_from(query.limit.clamp(1, 200)).unwrap_or(100);
        params.push(&limit_i64);
        sql.push_str(&format!(" order by id asc limit ${}", params.len()));

        let rows = client
            .client()
            .query(&sql, &params)
            .await
            .map_err(store_error)?;
        Ok(rows
            .iter()
            .map(|row| {
                let raw_payload: String = row.get(8);
                let payload: Value =
                    serde_json::from_str(&raw_payload).unwrap_or_else(|_| serde_json::json!({}));
                GraphEventRecord {
                    id: row.get(0),
                    at: row.get(1),
                    kind: row.get(2),
                    actor: row.get(3),
                    agent: row.get(4),
                    session_key: row.get(5),
                    workspace: row.get(6),
                    targets: row.get(7),
                    payload,
                }
            })
            .collect())
    }

    pub(super) async fn prune_graph_events(&self, older_than_iso: &str) -> Result<u64, StoreError> {
        self.transaction_result(|| async {
            self.active_client()?
                .execute(PRUNE_GRAPH_EVENTS, &[&older_than_iso])
                .await
                .map_err(store_error)
        })
        .await
    }
}
