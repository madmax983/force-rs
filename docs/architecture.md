# Architecture Documentation

Diagrams of the `force` crate's structure and main flows.

## C4 Context Diagram

```mermaid
C4Context
  title System Context Diagram for Force SDK

  Person(developer, "Developer", "A user of the Force SDK")
  System(force_sdk, "Force SDK", "Rust SDK for Salesforce")
  System_Ext(salesforce, "Salesforce API", "The external Salesforce platform")

  Rel(developer, force_sdk, "Uses")
  Rel(force_sdk, salesforce, "Make API calls")
```

## C4 Component Diagram

Modules and their dependencies. `Session` holds the shared state.

```mermaid
C4Component
  title Component Diagram for Force SDK

  Container_Boundary(sdk, "Force SDK") {
    Component(client, "Client Facade", "crates/force/client", "Public API Surface")
    Component(api, "API Handlers", "crates/force/api", "REST, Bulk, Composite logic")
    Component(session, "Session", "crates/force/session.rs", "Shared State (Config, Http, Tokens)")
    Component(auth, "Auth & Tokens", "crates/force/auth", "Authentication & Token Storage")
    Component(http, "HTTP Layer", "crates/force/http", "Resilience & Middleware")
    Component(types, "Domain Types", "crates/force/types", "Core domain primitives")

    Rel(client, api, "Exposes")
    Rel(client, session, "Uses (Shared State)")
    Rel(api, session, "Uses (Shared State)")
    Rel(session, auth, "Uses (TokenManager)")
    Rel(session, http, "Uses (HttpExecutor)")
    Rel(auth, types, "Uses")
    Rel(api, types, "Uses")
  }
```

## Class Diagram

Handlers share state through a thread-safe `Session` struct.

```mermaid
classDiagram
  class ForceClient {
    +rest() RestHandler
    +bulk() BulkHandler
  }
  class Session {
    +execute_request()
  }
  class TokenManager {
    +token() AccessToken
  }
  class Authenticator {
    <<interface>>
    +authenticate()
    +refresh()
  }
  class RestHandler

  ForceClient *-- Session : Shared State (Arc)
  RestHandler *-- Session : Shared State (Arc)
  Session --> TokenManager : Owns
  Session --> HttpExecutor : Owns
  TokenManager --> Authenticator : Uses (Strategy)
```

## Sequence Diagram: Token Storage

How the client gets and stores tokens through `Session` and `TokenManager`.

```mermaid
sequenceDiagram
    participant C as Client (ForceClient)
    participant S as Session
    participant TM as TokenManager
    participant A as Authenticator

    Note over C, TM: Token Retrieval Flow
    C->>S: token()
    S->>TM: token()
    TM->>TM: Check Internal Cache (Read Lock)
    alt Valid Token Exists
        TM-->>S: AccessToken
        S-->>C: AccessToken
    else Expired / None
        TM->>TM: Acquire Write Lock
        TM->>A: refresh() or authenticate()
        alt Success
            A-->>TM: New AccessToken
            TM->>TM: Update Cache
            TM-->>S: New AccessToken
            S-->>C: New AccessToken
        else Failure
            A-->>TM: Error
            TM-->>S: Error
            S-->>C: Error
        end
    end
```

## C4 Component Diagram: Bulk API & Smart Ingest

`SmartIngest` runs the whole bulk job lifecycle for you.

```mermaid
C4Component
  title Component Diagram for Bulk API & Smart Ingest

  Container_Boundary(bulk_mod, "Bulk Module") {
    Component(smart_ingest, "SmartIngest", "High-Level Utility", "Orchestrates streaming upload & polling")
    Component(bulk_handler, "BulkHandler", "API Facade", "Manages Job Lifecycle (Create, AddBatch, Close)")
    Component(csv_ser, "CSV Serializer", "csv crate", "Serializes Rust structs to CSV")

    Rel(smart_ingest, csv_ser, "Uses")
    Rel(smart_ingest, bulk_handler, "Calls")
  }

  System_Ext(sf_bulk, "Salesforce Bulk API 2.0")

  Rel(bulk_handler, sf_bulk, "HTTP/REST")
```

## Sequence Diagram: Smart Ingest Lifecycle

`SmartIngest::execute_stream`: chunking, upload and polling.

```mermaid
sequenceDiagram
    participant App
    participant SI as SmartIngest
    participant BH as BulkHandler
    participant SF as Salesforce API

    App->>SI: execute_stream(records)
    activate SI
    SI->>BH: create_job()
    BH->>SF: POST /jobs/ingest
    SF-->>BH: Job ID (Open)
    BH-->>SI: Job ID

    loop Every Batch (10k records)
        SI->>SI: Buffer & Serialize CSV
        SI->>BH: upload_batch()
        BH->>SF: PUT /jobs/ingest/.../batches
        SF-->>BH: 201 Created
    end

    SI->>BH: close_job()
    BH->>SF: PATCH /jobs/ingest/... (UploadComplete)
    SF-->>BH: 200 OK

    loop Polling
        SI->>BH: get_job()
        BH->>SF: GET /jobs/ingest/...
        SF-->>BH: Job Status
        alt JobComplete
            SI-->>App: JobInfo
        else Failed/Aborted
            SI-->>App: Error
        end
    end
    deactivate SI
```

## C4 Component Diagram: HTTP Layer

The HTTP layer is split into execution, retry and observability modules.

```mermaid
C4Component
  title Component Diagram for HTTP Layer

  Container_Boundary(http_mod, "HTTP Module") {
     Component(executor, "Executor", "executor.rs", "Request execution & Middleware orchestration")
     Component(retry, "Retry Logic", "retry.rs", "Backoff & idempotency policies")
     Component(telemetry, "Telemetry", "telemetry.rs", "Observability hooks & tracing context")
     Component(error, "Error Handling", "error.rs", "Response parsing & error mapping")

     Rel(executor, retry, "Uses")
     Rel(executor, telemetry, "Uses")
     Rel(executor, error, "Uses")
  }
```

## C4 Component Diagram: REST API Module

The REST API is split into one sub-module per operation group behind one handler.

```mermaid
C4Component
  title Component Diagram for REST API Module

  Container_Boundary(rest_mod, "REST API Module") {
     Component(handler, "RestHandler", "handler.rs", "Core HTTP execution and capabilities")
     Component(crud, "CRUD", "crud.rs", "Create, Read, Update, Delete operations")
     Component(query, "Query", "query.rs", "SOQL query execution")
     Component(query_stream, "Query Stream", "query_stream.rs", "Streaming SOQL queries")
     Component(search, "Search", "search.rs", "SOSL search execution")
     Component(describe, "Describe", "describe.rs", "Metadata describe operations")
     Component(limits, "Limits", "limits.rs", "Organization limits operations")
     Component(soql, "SOQL Builder", "soql.rs", "SOQL query builder utilities")
     Component(explain, "Query Plan", "explain.rs", "Query execution plan operations")

     Rel(crud, handler, "Uses")
     Rel(query, handler, "Uses")
     Rel(query_stream, handler, "Uses")
     Rel(search, handler, "Uses")
     Rel(describe, handler, "Uses")
     Rel(limits, handler, "Uses")
     Rel(soql, handler, "Uses")
     Rel(explain, handler, "Uses")
  }
```
