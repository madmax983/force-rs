# ADR-048: Marketing Cloud SOAP API in force-marketingcloud

**Status:** Accepted
**Date:** 2026-12-07
**Deciders:** Mark

## Context

[ADR-034](034-marketing-cloud-engagement-crate.md) shipped `force-marketingcloud` as
REST-first and deferred SOAP. Many Marketing Cloud tasks are still SOAP-only: retrieving
subscribers, lists, sends, tracking events (`OpenEvent`, `ClickEvent`, `BounceEvent`)
and data extension rows with filters; managing `Subscriber`, `List`,
`TriggeredSendDefinition` and data extension objects; and `Perform` actions such as
starting an import. The API is `POST {soap_instance_url}/Service.asmx` with a
`SOAPAction` header. The OAuth token from the existing `v2/token` call goes in a
`<fueloauth xmlns="http://exacttarget.com">` header. A retrieve returns up to 2,500
objects and `OverallStatus` `MoreDataAvailable` with a `RequestID` for the next page
(`ContinueRequest`).

## Decision

- A `soap` feature on `force-marketingcloud` (off by default, `dep:quick-xml`) with
  `client.soap()` → `SoapHandler`. REST-only users pay nothing.
- Untyped objects. The partner WSDL has hundreds of types, so `SoapObject` is an
  `xsi:type` plus ordered name/value fields, where a value is text or a nested object.
  Fields may repeat (`Attributes`, `Property`). Helpers cover the common shapes:
  `SoapObject::data_extension_row`, `SoapObject::properties()`,
  `RetrieveRequest::data_extension`. `delete` sends a `data_extension_row` as
  `Keys/Key`, the shape Marketing Cloud matches rows by, so one builder serves every call.
- `ClientIDs` repeats once per business unit (`<ClientIDs><ID>..</ID></ClientIDs>`), as
  the WSDL's unbounded `ClientID` element requires.
- Calls: `retrieve`, `retrieve_more`, `retrieve_all` (follows `ContinueRequest`, capped
  at `MAX_RETRIEVE_PAGES`), `create`, `update`, `upsert` (`SaveAction` `UpdateAdd` on
  `*`), `delete`, `perform`, `describe`, and `raw(action, body)` as an escape hatch.
- Filters are a typed tree: `Filter::Simple` (`SimpleFilterPart`) and `Filter::Complex`
  (`ComplexFilterPart` with `AND`/`OR`).
- Errors reuse `MarketingCloudError::Api`, so the enum does not change: a SOAP fault
  maps `faultcode` to `error_code`; an `Error...` overall status is `SOAP_ERROR`; a
  malformed response is `INVALID_XML`. Per-object failures in a save are `Ok`, as in the
  `force` SOAP and Composite APIs: check `SaveResponse::all_ok`.
- Invalid element or type names and empty inputs are `Configuration` errors before any
  request. Text is escaped; names are checked, never escaped.
- A fault saying the login failed or the token expired drops the cached token for that
  business unit and retries once. `for_business_unit(mid)` uses that unit's token.

## Consequences

- SOAP-only Marketing Cloud work no longer needs a hand-built envelope.
- Callers name fields and types as strings, as in the WSDL. A typo is a SOAP fault,
  not a compile error. Typed wrappers can be added later for the most used types.
- Tracking-event retrieves can be large: `retrieve_all` holds every page in memory.
  Use `retrieve` and `retrieve_more` to stream pages.
