//! AutoGUI MCP server + headless approval console + companion bridge + transports (stdio / loopback HTTP).

pub mod approval_console;
pub mod companion_bridge;
pub mod server;
pub mod transport;

pub use approval_console::{
    default_approval_file, fetch_pending, read_console_info, reply_approval, start_approval_console, ConsoleInfo,
};
pub use companion_bridge::{
    bridge_stdio_to_companion, bridge_streams, default_companion_file, discover_live_companion, generate_bearer_token,
    post_mcp_rpc, probe_companion, read_companion_info, remove_companion_info_if_owner, send_initial_bind,
    write_companion_info, CompanionEndpoint, DynamicStdioBridge,
};
pub use server::Server;
pub use transport::{bind_http_listener, serve_http, serve_http_listener, serve_stdio};
