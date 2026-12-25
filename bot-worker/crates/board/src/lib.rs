//! The Kanban board, crew runs and the mini bus: `src/state/board-*.ts`,
//! `sqlite-kanban-repository.ts`, `crew-run-*.ts`, `mini-bus-*.ts` and
//! `src/core/shared/board-plan.ts`, as far as the Bot background uses them.
pub mod board_plan;
pub mod board_service;
pub mod board_store;
pub mod board_store_schema;
pub mod crew_run_schema;
pub mod crew_run_store;
pub mod mini_bus_store;
pub mod mini_bus_store_schema;
mod sqlite;
mod sqlite_kanban_repository;
