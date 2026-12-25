//! `src/gateway/bus.ts`: this Bot's Agent Bus server. Managed workers discover
//! peers under `<hub>/bots` only, never the Bots of another installation.
use std::cell::Cell;
use std::rc::Rc;

use tb_bus::bus_config::load_bus_config;
use tb_bus::bus_handler::{BusTalkHandler, create_bus_talk_handler};
use tb_bus::bus_registry::{deregister_instance, prune_stale_instances, register_instance, resolve_channel_root};
use tb_bus::bus_server::{BUS_SERVER_SHUTDOWN_TIMEOUT_MS, BusServer, create_bus_server, start_bus_server, stop_bus_server};
use tb_core_api::Bridge;
use tb_js::Res;

#[derive(Clone)]
pub struct GatewayBus {
    server: BusServer,
    active: Rc<Cell<usize>>,
    channel_root: String,
    bot_id: String,
}

/// Counts one request until it ends, also when its caller hangs up.
struct Active(Rc<Cell<usize>>);

impl Active {
    fn enter(count: &Rc<Cell<usize>>) -> Self {
        count.set(count.get() + 1);
        Self(count.clone())
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

/// `None`: the Agent Bus is off for this Bot.
pub async fn start_gateway_bus(state_dir: &str, bot_id: &str, bridge: Bridge) -> Res<Option<GatewayBus>> {
    let Some(config) = load_bus_config(state_dir).await else { return Ok(None) };
    let channel_root = resolve_channel_root(state_dir);
    prune_stale_instances(&channel_root).await?;
    let execute = create_bus_talk_handler(bridge, state_dir, bot_id);
    let active = Rc::new(Cell::new(0));
    let counted: BusTalkHandler = {
        let active = active.clone();
        Rc::new(move |request, signal| {
            let guard = Active::enter(&active);
            let answer = execute(request, signal);
            Box::pin(async move {
                let _guard = guard;
                answer.await
            })
        })
    };
    let server = create_bus_server(bot_id, state_dir, counted, Some(config.secret.clone()));
    let registered = async {
        let port = start_bus_server(&server, config.port).await?;
        register_instance(&channel_root, bot_id, port, &config.secret).await
    };
    if let Err(error) = registered.await {
        stop_bus_server(&server, BUS_SERVER_SHUTDOWN_TIMEOUT_MS).await;
        return Err(error);
    }
    Ok(Some(GatewayBus { server, active, channel_root, bot_id: bot_id.to_owned() }))
}

impl GatewayBus {
    pub fn active_count(&self) -> usize {
        self.active.get()
    }

    pub async fn stop(&self) -> Res {
        stop_bus_server(&self.server, BUS_SERVER_SHUTDOWN_TIMEOUT_MS).await;
        deregister_instance(&self.channel_root, &self.bot_id).await
    }
}
