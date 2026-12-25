//! The Agent Bus, over which the Bots of one computer hand each other tasks
//! (`src/bus`), and the team commands built on it: `src/core/bus.ts`
//! and the command modules of `src/core/shared`.

pub mod board_commands;
pub mod board_plan;
pub mod bus;
pub mod bus_client;
pub mod bus_config;
pub mod bus_handler;
pub mod bus_http;
pub mod bus_protocol;
pub mod bus_registry;
pub mod bus_registry_schema;
pub mod bus_server;
pub mod crew_workflow;
pub mod delegation_commands;
pub mod delegation_plan;
pub mod error_presentation;
pub mod mini_bus_commands;
pub mod stage_instructions;
pub mod turn_bookkeeping;
