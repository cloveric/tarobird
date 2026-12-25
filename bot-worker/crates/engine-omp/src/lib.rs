//! The OMP (oh-my-pi) engine of the Bot worker: `omp --mode rpc-ui`, one
//! process per conversation, driven over standard input and output.

pub mod omp_bridge_extension;
pub mod omp_bridge_host;
pub mod omp_form;
pub mod omp_rpc_adapter;
pub mod omp_rpc_client;
pub mod omp_rpc_protocol;
pub mod omp_session_store;
pub mod omp_title;
