# API Catalog (MCP servers and REST APIs)

- **MCP servers** (Winter '27, v68.0+): register external MCP servers and manage
  their tools, prompts, and resources, so that Agentforce can use them. The
  handler manages registry records. It is not an MCP client.
- **REST APIs** (Spring '27, v69.0+): list, inspect, and delete the org's REST
  APIs, their versions, and their MuleSoft connections.

- **Feature flag:** `api_catalog`
- **Handler accessor:** `client.api_catalog()` → `ApiCatalogHandler`
- **Base path:** `/services/data/vXX.X/api-catalog/`

## Register an MCP server

```rust
use force::api::api_catalog::{McpServerAuthorizationInput, McpServerCreateInput};

let input = McpServerCreateInput::external("weather", "https://mcp.example.com/mcp")
    .with_authorization(McpServerAuthorizationInput::no_auth());
let created = client.api_catalog().create_mcp_server(&input).await?;

// Connect to the server again and read its current assets.
let fetched = client.api_catalog().fetch_mcp_server(&created.server.id).await?;
for asset in &fetched.assets {
    println!("{} {:?} {:?}", asset.name, asset.kind, asset.security_warning);
}
```

`McpServerAuthorizationInput::oauth(client_id, client_secret)` keeps the secret
out of `Debug` output.

| Method | HTTP | Purpose |
|---|---|---|
| `list_mcp_servers(&opts)` | `GET /mcp-servers` | List servers (filter by label, type, `ACTIVE`/`DISCONNECTED`) |
| `create_mcp_server(&input)` | `POST /mcp-servers` | Register a server; returns the first asset fetch |
| `get_mcp_server(id)` | `GET /mcp-servers/{id}` | Get one server |
| `update_mcp_server(id, &input)` | `PUT /mcp-servers/{id}` | Change label, description, URL, or auth |
| `delete_mcp_server(id)` | `DELETE /mcp-servers/{id}` | Remove a server |
| `fetch_mcp_server(id)` | `POST /mcp-servers/{id}/fetch` | Read assets from the live server |
| `list_mcp_server_assets(id)` | `GET /mcp-servers/{id}/assets` | List saved assets |
| `replace_mcp_server_assets(id, &input)` | `PUT /mcp-servers/{id}/assets` | Replace the saved asset list |

Unknown enum values from the server decode to `Unknown`. IDs must be
alphanumeric; the handler sends no request for a bad ID.

## Browse REST APIs

Needs an org on Spring '27 and `ClientConfig::api_version` at `v69.0` or
`latest`. The default version does not have these endpoints yet.

```rust
use force::api::api_catalog::RestApiSource;

let catalog = client.api_catalog();
// Pass `None` for all sources.
let apis = catalog.list_rest_apis(Some(&RestApiSource::Anypoint)).await?;
for api in &apis.rest_apis {
    for version in catalog.list_rest_api_versions(&api.id).await?.rest_api_versions {
        let ops = catalog.list_rest_api_operations(&api.id, &version.id).await?;
        for op in &ops.api_version_operations {
            println!("{} {:?}: {} {}", api.label, version.version, op.method, op.resource);
        }
    }
}
```

Paths below are under `/rest-apis`.

| Method | HTTP | Purpose |
|---|---|---|
| `list_rest_apis(source)` | `GET /` | List APIs from all sources or one |
| `get_rest_api(id)` | `GET /{id}` | Get one API |
| `delete_rest_api(id)` | `DELETE /{id}` | Remove an API and all its versions |
| `list_rest_api_versions(id)` | `GET /{id}/versions` | List versions |
| `get_rest_api_version(id, version)` | `GET /{id}/versions/{version}` | Get one version |
| `delete_rest_api_version(id, version)` | `DELETE /{id}/versions/{version}` | Remove one version |
| `list_rest_api_operations(id, version)` | `GET /{id}/versions/{version}/operations` | List operations |
| `list_rest_api_connections(id, version)` | `GET /{id}/versions/{version}/connections` | List connections |
| `get_rest_api_connection(id, version, connection)` | `GET .../connections/{connection}` | Get one connection |
| `update_rest_api_connection(id, version, connection, &input)` | `PATCH .../connections/{connection}` | Change a MuleSoft connection |
| `delete_rest_api_connection(id, version, connection)` | `DELETE .../connections/{connection}` | Delete a MuleSoft connection |

- **IDs** are opaque and have their own types (`RestApiId`, `RestApiVersionId`,
  `RestApiConnectionId`). They do not work with `/api-catalog/apis`.
- **Deletes** remove the catalog entry, not the API in its source system.
  Exception: an External Services API is also removed from External Services.
  A MuleSoft API comes back at the next sync unless you remove its Exchange tags.
- **Delete errors:** 400 for `Connect` and `NamedQuery` APIs, 409 if the API is
  in use or the connection is the default, 404 on a repeat delete.
- **List limit:** Salesforce documents at most 100 APIs, versions, or operations
  per list, and no paging.

## See also

- [ADR-035 — Winter '27 (v68.0) adoption](../../adr/035-winter-27-v68-adoption.md)
- [API Catalog Connect REST API guide](https://developer.salesforce.com/docs/platform/api-catalog-connectapi/guide/get-started.html)
- Rustdoc: `cargo doc --no-deps --features api_catalog --open` → `force::api::api_catalog`
