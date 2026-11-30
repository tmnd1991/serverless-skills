//! `azure/host.json` makes the Azure Functions host run the server as an MCP
//! custom handler: it must start the binary that `scripts/build.sh azure`
//! packages and proxy to the port the server listens on by default.

use serde_json::Value;

#[test]
fn host_json_runs_the_binary_as_an_mcp_custom_handler() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/azure/host.json");
    let host: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();

    assert_eq!(host["version"], "2.0");
    assert_eq!(host["configurationProfile"], "mcp-custom-handler");
    let handler = &host["customHandler"];
    assert_eq!(
        handler["description"]["defaultExecutablePath"],
        env!("CARGO_PKG_NAME")
    );
    assert_eq!(handler["port"], "8080");
    // Entra ID built-in auth in front of the app is the gate, not function keys.
    assert_eq!(handler["http"]["DefaultAuthorizationLevel"], "anonymous");
}
