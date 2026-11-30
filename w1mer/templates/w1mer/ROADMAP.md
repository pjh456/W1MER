# {project} — Roadmap

> Section order in the file = priority order (the template puts performance
> first, backlog last); custom sections work the same way — `list` and
> `re-rank` follow file order.
> Within a section, open rows are ranked by `Defer` (desc), then ID.
> `Defer` counts how many times the task was skipped (`w1mer defer <id>`).
> Each completed task: `w1mer set task <id> --state done --effect "<one-line
> measured summary>"`; full data goes to the results archive.
> Parents close (or reopen) automatically once their whole subtree finishes;
> never edit parent rows by hand.
> Insert new items with derived sub-ids (`05.1`, `05.1.2`); never batch-renumber.

## ID rules

- Unbounded rolling hierarchical IDs: `01`, `05`, `05.1`, `05.1.1`, ...
- Children branch deeper on demand (sub-batch fixes, review follow-ups).
- Ordering: pre-order traversal (parent first, children right behind).
- Cross-references stay stable; derived ids link review/results/bug docs.

## Status states

`todo` `done` `reviewed` `issue`

## 一、Performance

| # | Task | Doc | Status | Defer | Effect |
|---|------|-----|--------|-------|--------|
<!-- w1mer:task:perf -->

## 二、Bug fixes

| # | Task | Doc | Status | Defer | Effect |
|---|------|-----|--------|-------|--------|
<!-- w1mer:task:bug -->

## 三、Features

| # | Task | Doc | Status | Defer | Effect |
|---|------|-----|--------|-------|--------|
<!-- w1mer:task:feature -->

## 四、Infrastructure

| # | Task | Doc | Status | Defer | Effect |
|---|------|-----|--------|-------|--------|
<!-- w1mer:task:infra -->

## 五、Backlog

(Items awaiting re-prioritization)
<!-- w1mer:task:backlog -->
