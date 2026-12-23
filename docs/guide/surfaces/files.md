# Files API

Upload and download Salesforce Files (`ContentVersion`) and link them to records
(`ContentDocumentLink`).

- **Feature flag:** `files` (depends on `rest`)
- **Accessor:** `client.files()` → `FilesHandler`

```toml
force = { version = "...", features = ["files"] }
```

## Methods

`upload`, `download`, `link_to_record`. Bodies are held in memory, not streamed, and
capped at 100 MiB (`ContentVersion`) / 10 MiB (`ContentDocumentLink` response).
IDs are `SalesforceId`. Feature-gate rationale: [ADR-004](../../adr/004-feature-gates.md).

```rust
// Upload a new ContentVersion
let content_version_id = client.files()
    .upload("Invoice", "invoice.pdf", file_bytes)
    .await?;

// Download it back
let bytes = client.files().download(&content_version_id).await?;

// Link the resulting ContentDocument to a record (Account, Contact, ...)
client.files()
    .link_to_record(&content_document_id, &account_id)
    .await?;
```

## See also

- Rustdoc: `cargo doc --no-deps --features files --open` → `force::api::files`
