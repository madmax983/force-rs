//! Metadata API SOAP bodies and response parsing.
//!
//! Bodies are assembled as strings with every caller value XML-escaped.
//! Responses are parsed with the SOAP module's prefix-agnostic DOM.

use super::types::{
    AsyncProcessId, CancelDeployResult, DeployDetails, DeployMessage, DeployOptions, DeployResult,
    DeployStatus, FileProperties, RetrieveMessage, RetrieveRequest, RetrieveResult, RetrieveStatus,
    RunTestFailure, RunTestsResult,
};
use crate::api::soap::envelope::escape_text;
use crate::api::soap::parse::{Node, parse_document};
use crate::error::{ForceError, Result};
use crate::types::ApiVersion;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// Metadata API namespace.
const NS_METADATA: &str = "http://soap.sforce.com/2006/04/metadata";
/// SOAP envelope namespace.
const NS_ENVELOPE: &str = "http://schemas.xmlsoap.org/soap/envelope/";

/// Wraps an operation body in an envelope with the metadata `SessionHeader`.
pub fn build_envelope(session_id: &str, body: &str) -> String {
    let mut out = String::with_capacity(body.len() + session_id.len() + 320);
    out.push_str(r#"<?xml version="1.0" encoding="UTF-8"?>"#);
    out.push_str("<soapenv:Envelope xmlns:soapenv=\"");
    out.push_str(NS_ENVELOPE);
    out.push_str("\" xmlns:met=\"");
    out.push_str(NS_METADATA);
    out.push_str("\"><soapenv:Header><met:SessionHeader><met:sessionId>");
    out.push_str(&escape_text(session_id));
    out.push_str("</met:sessionId></met:SessionHeader></soapenv:Header><soapenv:Body>");
    out.push_str(body);
    out.push_str("</soapenv:Body></soapenv:Envelope>");
    out
}

/// Appends `<met:{name}>{escaped value}</met:{name}>`.
fn element(out: &mut String, name: &str, value: &str) {
    out.push_str("<met:");
    out.push_str(name);
    out.push('>');
    out.push_str(&escape_text(value));
    out.push_str("</met:");
    out.push_str(name);
    out.push('>');
}

fn bool_element(out: &mut String, name: &str, value: Option<bool>) {
    if let Some(v) = value {
        element(out, name, if v { "true" } else { "false" });
    }
}

/// `deploy` body. Elements follow the WSDL sequence order.
pub fn deploy_body(zip: &[u8], options: &DeployOptions) -> String {
    let encoded = STANDARD.encode(zip);
    let mut out = String::with_capacity(encoded.len() + 512);
    out.push_str("<met:deploy><met:ZipFile>");
    out.push_str(&encoded);
    out.push_str("</met:ZipFile><met:DeployOptions>");
    bool_element(&mut out, "allowMissingFiles", options.allow_missing_files);
    bool_element(&mut out, "autoUpdatePackage", options.auto_update_package);
    bool_element(&mut out, "checkOnly", options.check_only);
    bool_element(&mut out, "ignoreWarnings", options.ignore_warnings);
    bool_element(&mut out, "performRetrieve", options.perform_retrieve);
    bool_element(&mut out, "purgeOnDelete", options.purge_on_delete);
    bool_element(&mut out, "rollbackOnError", options.rollback_on_error);
    for test in &options.run_tests {
        element(&mut out, "runTests", test);
    }
    bool_element(&mut out, "singlePackage", options.single_package);
    if let Some(level) = &options.test_level {
        element(&mut out, "testLevel", level.as_str());
    }
    out.push_str("</met:DeployOptions></met:deploy>");
    out
}

/// `checkDeployStatus` body.
pub fn check_deploy_status_body(id: &AsyncProcessId, include_details: bool) -> String {
    let mut out = String::from("<met:checkDeployStatus>");
    element(&mut out, "asyncProcessId", id.as_str());
    bool_element(&mut out, "includeDetails", Some(include_details));
    out.push_str("</met:checkDeployStatus>");
    out
}

/// `cancelDeploy` body.
pub fn cancel_deploy_body(id: &AsyncProcessId) -> String {
    let mut out = String::from("<met:cancelDeploy>");
    element(&mut out, "String", id.as_str());
    out.push_str("</met:cancelDeploy>");
    out
}

/// `deployRecentValidation` body.
pub fn deploy_recent_validation_body(validation_id: &AsyncProcessId) -> String {
    let mut out = String::from("<met:deployRecentValidation>");
    element(&mut out, "validationId", validation_id.as_str());
    out.push_str("</met:deployRecentValidation>");
    out
}

/// `retrieve` body. `api_version` is used when the request sets none.
pub fn retrieve_body(request: &RetrieveRequest, api_version: ApiVersion) -> String {
    let version = request.api_version.unwrap_or(api_version).number();
    let mut out = String::from("<met:retrieve><met:retrieveRequest>");
    element(&mut out, "apiVersion", &version);
    for name in &request.package_names {
        element(&mut out, "packageNames", name);
    }
    bool_element(&mut out, "singlePackage", Some(request.single_package));
    for file in &request.specific_files {
        element(&mut out, "specificFiles", file);
    }
    if !request.unpackaged.is_empty() {
        out.push_str("<met:unpackaged>");
        for t in &request.unpackaged {
            out.push_str("<met:types>");
            for m in &t.members {
                element(&mut out, "members", m);
            }
            element(&mut out, "name", &t.name);
            out.push_str("</met:types>");
        }
        element(&mut out, "version", &version);
        out.push_str("</met:unpackaged>");
    }
    out.push_str("</met:retrieveRequest></met:retrieve>");
    out
}

/// `checkRetrieveStatus` body.
pub fn check_retrieve_status_body(id: &AsyncProcessId, include_zip: bool) -> String {
    let mut out = String::from("<met:checkRetrieveStatus>");
    element(&mut out, "asyncProcessId", id.as_str());
    bool_element(&mut out, "includeZip", Some(include_zip));
    out.push_str("</met:checkRetrieveStatus>");
    out
}

// ─── Parsing ────────────────────────────────────────────────────────────────

/// Finds `<Body>/<xResponse>/<result>`.
fn result_node(root: &Node) -> Result<&Node> {
    root.find_descendant("Body")
        .and_then(|b| b.children.iter().find(|c| !c.name.is_empty()))
        .and_then(|r| r.find_child("result"))
        .ok_or_else(|| {
            ForceError::InvalidInput("Metadata API response has no <result> element".to_string())
        })
}

fn opt_text(node: &Node, name: &str) -> Option<String> {
    node.child_text(name).filter(|s| !s.is_empty())
}

fn flag(node: &Node, name: &str) -> bool {
    node.child_bool(name).unwrap_or(false)
}

fn int(node: &Node, name: &str) -> i64 {
    node.child_i64(name).unwrap_or(0)
}

/// Parses a response whose `<result>` is an async process ID, either directly
/// (`deployRecentValidation`) or as `<result><id>` (`deploy`, `retrieve`).
pub fn parse_async_id(xml: &str) -> Result<AsyncProcessId> {
    let root = parse_document(xml)?;
    let result = result_node(&root)?;
    let id = result
        .child_text("id")
        .unwrap_or_else(|| result.text_owned());
    AsyncProcessId::new(id)
}

fn deploy_message(n: &Node) -> DeployMessage {
    DeployMessage {
        changed: flag(n, "changed"),
        created: flag(n, "created"),
        deleted: flag(n, "deleted"),
        success: flag(n, "success"),
        component_type: opt_text(n, "componentType"),
        file_name: opt_text(n, "fileName"),
        full_name: opt_text(n, "fullName"),
        id: opt_text(n, "id"),
        problem: opt_text(n, "problem"),
        problem_type: opt_text(n, "problemType"),
        line_number: n.child_i64("lineNumber"),
        column_number: n.child_i64("columnNumber"),
    }
}

fn run_tests_result(n: &Node) -> RunTestsResult {
    RunTestsResult {
        num_tests_run: int(n, "numTestsRun"),
        num_failures: int(n, "numFailures"),
        failures: n
            .children_named("failures")
            .map(|f| RunTestFailure {
                name: opt_text(f, "name"),
                method_name: opt_text(f, "methodName"),
                message: opt_text(f, "message"),
                stack_trace: opt_text(f, "stackTrace"),
            })
            .collect(),
        code_coverage_warnings: n
            .children_named("codeCoverageWarnings")
            .filter_map(|w| opt_text(w, "message"))
            .collect(),
    }
}

/// Parses a `checkDeployStatus` response.
pub fn parse_deploy_result(xml: &str) -> Result<DeployResult> {
    let root = parse_document(xml)?;
    let r = result_node(&root)?;
    let details = r
        .find_child("details")
        .map_or_else(DeployDetails::default, |d| DeployDetails {
            component_failures: d
                .children_named("componentFailures")
                .map(deploy_message)
                .collect(),
            component_successes: d
                .children_named("componentSuccesses")
                .map(deploy_message)
                .collect(),
            run_test_result: d.find_child("runTestResult").map(run_tests_result),
        });
    Ok(DeployResult {
        id: r.child_text("id").unwrap_or_default(),
        status: DeployStatus::parse(&r.child_text("status").unwrap_or_default()),
        done: flag(r, "done"),
        success: flag(r, "success"),
        check_only: flag(r, "checkOnly"),
        number_components_total: int(r, "numberComponentsTotal"),
        number_components_deployed: int(r, "numberComponentsDeployed"),
        number_component_errors: int(r, "numberComponentErrors"),
        number_tests_total: int(r, "numberTestsTotal"),
        number_tests_completed: int(r, "numberTestsCompleted"),
        number_test_errors: int(r, "numberTestErrors"),
        error_message: opt_text(r, "errorMessage"),
        error_status_code: opt_text(r, "errorStatusCode"),
        state_detail: opt_text(r, "stateDetail"),
        details,
    })
}

/// Parses a `cancelDeploy` response.
pub fn parse_cancel_deploy(xml: &str) -> Result<CancelDeployResult> {
    let root = parse_document(xml)?;
    let r = result_node(&root)?;
    Ok(CancelDeployResult {
        id: r.child_text("id").unwrap_or_default(),
        done: flag(r, "done"),
    })
}

/// Parses a `checkRetrieveStatus` response, decoding the zip when present.
pub fn parse_retrieve_result(xml: &str) -> Result<RetrieveResult> {
    let root = parse_document(xml)?;
    let r = result_node(&root)?;
    let zip_file = match opt_text(r, "zipFile") {
        Some(b64) => {
            let cleaned: String = b64.split_ascii_whitespace().collect();
            Some(STANDARD.decode(cleaned.as_bytes()).map_err(|e| {
                ForceError::InvalidInput(format!("retrieve zipFile is not valid base64: {e}"))
            })?)
        }
        None => None,
    };
    Ok(RetrieveResult {
        id: r.child_text("id").unwrap_or_default(),
        status: RetrieveStatus::parse(&r.child_text("status").unwrap_or_default()),
        done: flag(r, "done"),
        success: flag(r, "success"),
        error_message: opt_text(r, "errorMessage"),
        error_status_code: opt_text(r, "errorStatusCode"),
        file_properties: r
            .children_named("fileProperties")
            .map(|f| FileProperties {
                file_name: f.child_text("fileName").unwrap_or_default(),
                full_name: f.child_text("fullName").unwrap_or_default(),
                component_type: f.child_text("type").unwrap_or_default(),
                id: opt_text(f, "id"),
                namespace_prefix: opt_text(f, "namespacePrefix"),
            })
            .collect(),
        messages: r
            .children_named("messages")
            .map(|m| RetrieveMessage {
                file_name: m.child_text("fileName").unwrap_or_default(),
                problem: m.child_text("problem").unwrap_or_default(),
            })
            .collect(),
        zip_file,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::metadata::types::{PackageTypeMembers, TestLevel};
    use crate::test_utils::must::Must;

    fn wrap(op: &str, result: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/" xmlns="http://soap.sforce.com/2006/04/metadata"><soapenv:Body><{op}Response><result>{result}</result></{op}Response></soapenv:Body></soapenv:Envelope>"#
        )
    }

    #[test]
    fn envelope_escapes_session() {
        let e = build_envelope("a<b&c", "<met:x/>");
        assert!(e.contains("<met:sessionId>a&lt;b&amp;c</met:sessionId>"));
        assert!(e.contains(NS_METADATA));
        assert!(e.contains("<soapenv:Body><met:x/></soapenv:Body>"));
    }

    #[test]
    fn deploy_body_orders_and_omits_unset_options() {
        let opts = DeployOptions {
            check_only: Some(true),
            rollback_on_error: Some(true),
            run_tests: vec!["ATest".into(), "B<Test".into()],
            test_level: Some(TestLevel::RunSpecifiedTests),
            ..DeployOptions::default()
        };
        let b = deploy_body(b"PK\x03\x04", &opts);
        assert!(
            b.starts_with("<met:deploy><met:ZipFile>UEsDBA==</met:ZipFile><met:DeployOptions>")
        );
        let order = [
            "checkOnly",
            "rollbackOnError",
            "runTests>ATest",
            "runTests>B&lt;Test",
            "testLevel>RunSpecifiedTests",
        ];
        let mut last = 0;
        for o in order {
            let i = b.find(o).must();
            assert!(i > last, "{o} out of order in {b}");
            last = i;
        }
        assert!(!b.contains("ignoreWarnings"));
        assert!(!b.contains("singlePackage"));
    }

    #[test]
    fn retrieve_body_manifest() {
        let mut req = RetrieveRequest::unpackaged(vec![
            PackageTypeMembers::new("ApexClass", ["*"]),
            PackageTypeMembers::new("CustomObject", ["Account"]),
        ]);
        req.specific_files.push("classes/A.cls".into());
        let b = retrieve_body(&req, ApiVersion::V68);
        assert_eq!(
            b,
            "<met:retrieve><met:retrieveRequest><met:apiVersion>68.0</met:apiVersion>\
<met:singlePackage>true</met:singlePackage><met:specificFiles>classes/A.cls</met:specificFiles>\
<met:unpackaged><met:types><met:members>*</met:members><met:name>ApexClass</met:name></met:types>\
<met:types><met:members>Account</met:members><met:name>CustomObject</met:name></met:types>\
<met:version>68.0</met:version></met:unpackaged></met:retrieveRequest></met:retrieve>"
        );
        let p = retrieve_body(&RetrieveRequest::packages(["Pkg"]), ApiVersion::V60);
        assert!(p.contains("<met:packageNames>Pkg</met:packageNames>"));
        assert!(!p.contains("unpackaged"));
    }

    #[test]
    fn status_bodies() {
        let id = AsyncProcessId::new("0Af000000000001").must();
        assert!(
            check_deploy_status_body(&id, true)
                .contains("<met:includeDetails>true</met:includeDetails>")
        );
        assert!(
            check_retrieve_status_body(&id, false)
                .contains("<met:includeZip>false</met:includeZip>")
        );
        assert!(cancel_deploy_body(&id).contains("<met:String>0Af000000000001</met:String>"));
        assert!(deploy_recent_validation_body(&id).contains("<met:validationId>"));
    }

    #[test]
    fn parses_async_id_both_shapes() {
        let a = parse_async_id(&wrap(
            "deploy",
            "<done>false</done><id>0Af000000000001AAA</id><state>Queued</state>",
        ))
        .must();
        assert_eq!(a.as_str(), "0Af000000000001AAA");
        let b = parse_async_id(&wrap("deployRecentValidation", "0Af000000000002AAA")).must();
        assert_eq!(b.as_str(), "0Af000000000002AAA");
        assert!(parse_async_id(&wrap("deploy", "<id>bad id</id>")).is_err());
        assert!(parse_async_id("<x/>").is_err());
    }

    #[test]
    fn parses_failed_deploy_with_details() {
        let xml = wrap(
            "checkDeployStatus",
            "<checkOnly>false</checkOnly><details>\
<componentFailures><changed>false</changed><columnNumber>5</columnNumber><componentType>ApexClass</componentType>\
<created>false</created><deleted>false</deleted><fileName>classes/Foo.cls</fileName><fullName>Foo</fullName>\
<lineNumber>12</lineNumber><problem>Variable does not exist: x</problem><problemType>Error</problemType><success>false</success></componentFailures>\
<componentSuccesses><componentType>ApexClass</componentType><fullName>Bar</fullName><success>true</success><changed>true</changed></componentSuccesses>\
<runTestResult><numFailures>1</numFailures><numTestsRun>3</numTestsRun>\
<failures><message>Assertion failed</message><methodName>testIt</methodName><name>FooTest</name><stackTrace>Class.FooTest: line 4</stackTrace></failures>\
<codeCoverageWarnings><message>Average test coverage is 70%</message></codeCoverageWarnings></runTestResult>\
</details><done>true</done><errorMessage>Deploy failed</errorMessage><id>0Af000000000001AAA</id>\
<numberComponentErrors>1</numberComponentErrors><numberComponentsDeployed>1</numberComponentsDeployed><numberComponentsTotal>2</numberComponentsTotal>\
<numberTestErrors>1</numberTestErrors><numberTestsCompleted>2</numberTestsCompleted><numberTestsTotal>3</numberTestsTotal>\
<status>Failed</status><success>false</success>",
        );
        let r = parse_deploy_result(&xml).must();
        assert_eq!(r.status, DeployStatus::Failed);
        assert!(r.done && !r.success && r.is_done());
        assert_eq!(r.number_component_errors, 1);
        let f = &r.details.component_failures[0];
        assert_eq!(f.full_name.as_deref(), Some("Foo"));
        assert_eq!(f.line_number, Some(12));
        assert_eq!(f.column_number, Some(5));
        assert_eq!(f.problem.as_deref(), Some("Variable does not exist: x"));
        assert!(r.details.component_successes[0].changed);
        let t = r.details.run_test_result.as_ref().must();
        assert_eq!((t.num_tests_run, t.num_failures), (3, 1));
        assert_eq!(t.failures[0].method_name.as_deref(), Some("testIt"));
        assert_eq!(
            t.code_coverage_warnings,
            vec!["Average test coverage is 70%"]
        );
    }

    #[test]
    fn parses_in_progress_deploy_without_details() {
        let r = parse_deploy_result(&wrap(
            "checkDeployStatus",
            "<done>false</done><id>0Af000000000001AAA</id><status>InProgress</status><stateDetail>Running Test: A.b</stateDetail><success>false</success>",
        ))
        .must();
        assert_eq!(r.status, DeployStatus::InProgress);
        assert!(!r.is_done());
        assert_eq!(r.state_detail.as_deref(), Some("Running Test: A.b"));
        assert_eq!(r.details, DeployDetails::default());
    }

    #[test]
    fn parses_retrieve_with_zip_and_messages() {
        let zip = STANDARD.encode(b"PK-zip-bytes");
        let xml = wrap(
            "checkRetrieveStatus",
            &format!(
                "<done>true</done><fileProperties><fileName>unpackaged/classes/A.cls</fileName><fullName>A</fullName><id>01p000000000001</id><type>ApexClass</type></fileProperties>\
<id>09S000000000001AAA</id><messages><fileName>unpackaged/package.xml</fileName><problem>Entity of type 'ApexClass' named 'Nope' cannot be found</problem></messages>\
<status>Succeeded</status><success>true</success><zipFile>{}\n{}</zipFile>",
                &zip[..4],
                &zip[4..]
            ),
        );
        let r = parse_retrieve_result(&xml).must();
        assert!(r.is_done() && r.success);
        assert_eq!(r.zip_file.as_deref(), Some(&b"PK-zip-bytes"[..]));
        assert_eq!(r.file_properties[0].component_type, "ApexClass");
        assert!(r.messages[0].problem.contains("cannot be found"));
    }

    #[test]
    fn retrieve_bad_base64_is_error() {
        let xml = wrap(
            "checkRetrieveStatus",
            "<done>true</done><status>Succeeded</status><zipFile>!!!</zipFile>",
        );
        assert!(parse_retrieve_result(&xml).is_err());
    }

    #[test]
    fn parses_cancel() {
        let r = parse_cancel_deploy(&wrap(
            "cancelDeploy",
            "<done>false</done><id>0Af000000000001AAA</id>",
        ))
        .must();
        assert!(!r.done);
        assert_eq!(r.id, "0Af000000000001AAA");
    }
}
