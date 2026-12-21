# {project} — Roadmap

> This file is a read-only export view since 0.5.0. The task fact source is
> `.w1mer/tasks/` (one directory per task id, every level holding
> `task.toml`); regenerate this view with `w1mer roadmap export`.
> Section order comes from `tasks/sections.txt`; within a section, open
> tasks are ranked by `Defer` (desc), then ID. `Defer` counts how many times
> a task was skipped (`w1mer defer <id>`).
> Each completed task: `w1mer set task <id> --state done --effect "<one-line
> measured summary>"`; full data goes to the task-side results document.
> Parents close (or reopen) automatically once their whole subtree finishes;
> never edit parent tasks or this view by hand.
> Insert new tasks with derived sub-ids (`05.1`, `05.1.2`); never batch-renumber.

## ID rules

- Unbounded rolling hierarchical IDs: `01`, `05`, `05.1`, `05.1.1`, ...
- Children branch deeper on demand (sub-batch fixes, review follow-ups).
- Ordering: pre-order traversal (parent first, children right behind).
- Cross-references stay stable; task-side docs live beside `task.toml`.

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
