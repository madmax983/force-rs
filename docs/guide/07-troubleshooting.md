# 07 — Troubleshooting first-run errors

Error messages from `force` link here. Each row: the message fragment, the cause, what to do.

| Message contains | Cause | Fix |
|---|---|---|
| `invalid_client_id` / `invalid_client` | Wrong consumer key or secret, or the Connected App has not propagated yet (can take a few minutes). | In Setup > App Manager > your app > *Manage Consumer Details*, copy the key and secret again. |
| `no client credentials user` | Client Credentials flow is enabled but no *Run As* user is set. | Setup > App Manager > your app > *Manage* > *Edit Policies* > Client Credentials Flow > set **Run As**. |
| `invalid_grant` | Flow not enabled for the app, or credentials/user/login URL belong to a different org (production vs sandbox vs My Domain). | Enable the flow on the Connected App and make sure `Environment`/token URL match the org. See [02 — Choosing an Auth Flow](02-choosing-an-auth-flow.md). |
| `The device flow is supported only for local external client apps` | Since 2026-11-30 Salesforce rejects the Device Flow from Connected Apps, packaged apps and apps with another OAuth flow enabled. | Use a local External Client App with only the device flow on. See [Device Flow](02-choosing-an-auth-flow.md#device-flow-feature-device_flow). |
| `API_DISABLED_FOR_ORG` | The org edition has no API access or the user lacks **API Enabled**. | Use an edition with API access (Developer Edition is free) and grant the permission to the profile/permission set. |
| `MALFORMED_QUERY` | SOQL syntax error or unknown field/object. | Check the query against the object's fields (`describe`). |
| `NOT_FOUND` (404) | Wrong sObject/record name or an API version the org does not support. | Check the API name (custom objects end in `__c`) and the configured API version. |
| `is retired (HTTP 410)` | The configured API version has been retired by Salesforce. Versions 7.0–30.0 are retired; 31.0–40.0 become unsupported in Summer '27 and are retired in Summer '28. The error is `HttpError::ApiVersionRetired` (check with `ForceError::is_api_version_retired`). | Set `ClientConfig::api_version` to a supported version, such as the crate default (`ApiVersion::DEFAULT`). See [Salesforce's API end-of-life policy](https://developer.salesforce.com/docs/platform/api-rest/guide/api-rest-eol.html). |
| `HTTP 410` (other) | At a supported API version, 410 GONE means the resource itself was retired or removed. | Check the resource path and the release notes for the replacement resource. |
