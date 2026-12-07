#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use wiremock::matchers::{body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn server_with_token(expect_tokens: u64) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v2/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "tok<&>",
            "token_type": "Bearer",
            "expires_in": 1080,
            "soap_instance_url": format!("{}/", server.uri()),
            "rest_instance_url": format!("{}/", server.uri()),
        })))
        .expect(expect_tokens)
        .mount(&server)
        .await;
    server
}

fn client(server: &MockServer) -> MarketingCloudClient {
    MarketingCloudClient::builder()
        .tenant_subdomain("test-sub")
        .client_credentials("id", "secret")
        .auth_url(format!("{}/v2/token", server.uri()))
        .build()
        .unwrap()
}

fn envelope(body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?><soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><soap:Header/><soap:Body>{body}</soap:Body></soap:Envelope>"#
    )
}

fn xml_response(status: u16, body: &str) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .insert_header("content-type", "text/xml; charset=utf-8")
        .set_body_string(envelope(body))
}

fn row(email: &str) -> String {
    format!(
        r#"<Results xsi:type="DataExtensionObject"><PartnerKey xsi:nil="true"/><Properties><Property><Name>Email</Name><Value>{email}</Value></Property><Property><Name>Points</Name><Value>7</Value></Property></Properties></Results>"#
    )
}

#[tokio::test]
async fn retrieve_all_follows_continue_requests() {
    let server = server_with_token(1).await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .and(header("SOAPAction", "Retrieve"))
        .and(body_string_contains(r#"<fueloauth xmlns="http://exacttarget.com">tok&lt;&amp;&gt;</fueloauth>"#))
        .and(body_string_contains("<ObjectType>DataExtensionObject[Members]</ObjectType><Properties>Email</Properties><Properties>Points</Properties>"))
        .and(body_string_contains(r#"<Filter xsi:type="ComplexFilterPart"><LeftOperand xsi:type="SimpleFilterPart"><Property>Points</Property><SimpleOperator>greaterThan</SimpleOperator><Value>5</Value></LeftOperand><LogicalOperator>AND</LogicalOperator><RightOperand xsi:type="SimpleFilterPart"><Property>Email</Property><SimpleOperator>isNotNull</SimpleOperator></RightOperand></Filter>"#))
        .and(body_string_contains(
            "<ClientIDs><ID>123</ID></ClientIDs><ClientIDs><ID>456</ID></ClientIDs>",
        ))
        .and(body_string_contains("<QueryAllAccounts>true</QueryAllAccounts>"))
        .respond_with(xml_response(
            200,
            &format!(
                "<RetrieveResponseMsg xmlns=\"http://exacttarget.com/wsdl/partnerAPI\"><OverallStatus>MoreDataAvailable</OverallStatus><RequestID>req-1</RequestID>{}</RetrieveResponseMsg>",
                row("a@x.io")
            ),
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .and(body_string_contains("<ContinueRequest>req-1</ContinueRequest>"))
        .respond_with(xml_response(
            200,
            &format!(
                "<RetrieveResponseMsg><OverallStatus>OK</OverallStatus><RequestID>req-2</RequestID>{}</RetrieveResponseMsg>",
                row("b@x.io")
            ),
        ))
        .expect(1)
        .mount(&server)
        .await;

    let request = RetrieveRequest::data_extension("Members", ["Email", "Points"])
        .filter(
            Filter::simple("Points", SimpleOperator::GreaterThan, ["5"]).and(Filter::simple(
                "Email",
                SimpleOperator::IsNotNull,
                Vec::<String>::new(),
            )),
        )
        .client_id("123")
        .client_id("456")
        .query_all_accounts();
    let rows = client(&server).soap().retrieve_all(&request).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].object_type.as_deref(), Some("DataExtensionObject"));
    assert_eq!(
        rows[1].properties().get("Email").map(String::as_str),
        Some("b@x.io")
    );
    assert_eq!(rows[0].get("PartnerKey"), Some(""));
}

#[tokio::test]
async fn upsert_sends_update_add_and_keeps_per_object_failures() {
    let server = server_with_token(1).await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .and(header("SOAPAction", "Update"))
        .and(body_string_contains("<SaveOptions><SaveOption><PropertyName>*</PropertyName><SaveAction>UpdateAdd</SaveAction></SaveOption></SaveOptions>"))
        .and(body_string_contains(r#"<Objects xsi:type="DataExtensionObject"><CustomerKey>Members</CustomerKey><Properties><Property><Name>Email</Name><Value>a&amp;b@x.io</Value></Property></Properties></Objects>"#))
        .respond_with(xml_response(
            200,
            r#"<UpdateResponse xmlns="http://exacttarget.com/wsdl/partnerAPI"><Results><StatusCode>OK</StatusCode><StatusMessage>Updated</StatusMessage><OrdinalID>0</OrdinalID></Results><Results><StatusCode>Error</StatusCode><StatusMessage>Bad email</StatusMessage><OrdinalID>1</OrdinalID><ErrorCode>12000</ErrorCode></Results><RequestID>r</RequestID><OverallStatus>Has Errors</OverallStatus></UpdateResponse>"#,
        ))
        .expect(1)
        .mount(&server)
        .await;

    let rows = [
        SoapObject::data_extension_row("Members", [("Email", "a&b@x.io")]),
        SoapObject::data_extension_row("Members", [("Email", "nope")]),
    ];
    let response = client(&server).soap().upsert(&rows).await.unwrap();
    assert_eq!(response.overall_status, "Has Errors");
    assert!(!response.all_ok());
    assert!(response.results[0].is_ok());
    assert_eq!(response.results[1].error_code, Some(12000));
    assert_eq!(response.results[1].ordinal_id, Some(1));
    assert_eq!(response.request_id.as_deref(), Some("r"));
}

#[tokio::test]
async fn create_delete_and_perform() {
    let server = server_with_token(1).await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .and(header("SOAPAction", "Create"))
        .and(body_string_contains(r#"<CreateRequest xmlns="http://exacttarget.com/wsdl/partnerAPI"><Options></Options><Objects xsi:type="Subscriber"><EmailAddress>a@x.io</EmailAddress><SubscriberKey>k1</SubscriberKey><Attributes><Name>First</Name><Value>Ann</Value></Attributes></Objects></CreateRequest>"#))
        .respond_with(xml_response(
            200,
            r#"<CreateResponse><Results><StatusCode>OK</StatusCode><NewID>42</NewID><NewObjectID>guid-1</NewObjectID><Object xsi:type="Subscriber"><SubscriberKey>k1</SubscriberKey></Object></Results><OverallStatus>OK</OverallStatus></CreateResponse>"#,
        ))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .and(header("SOAPAction", "Delete"))
        .and(body_string_contains("<DeleteRequest"))
        .respond_with(xml_response(
            200,
            r"<DeleteResponse><Results><StatusCode>OK</StatusCode></Results><OverallStatus>OK</OverallStatus></DeleteResponse>",
        ))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .and(header("SOAPAction", "Perform"))
        .and(body_string_contains(r#"<Action>start</Action><Definitions><Definition xsi:type="ImportDefinition"><CustomerKey>imp</CustomerKey></Definition></Definitions>"#))
        .respond_with(xml_response(
            200,
            r"<PerformResponseMsg><Results><Result><StatusCode>OK</StatusCode><StatusMessage>Started</StatusMessage></Result></Results><OverallStatus>OK</OverallStatus></PerformResponseMsg>",
        ))
        .mount(&server)
        .await;

    let client = client(&server);
    let soap = client.soap();
    let subscriber = SoapObject::new("Subscriber")
        .with("EmailAddress", "a@x.io")
        .with("SubscriberKey", "k1")
        .with_object(
            "Attributes",
            SoapObject::nested()
                .with("Name", "First")
                .with("Value", "Ann"),
        );
    let created = soap
        .create(std::slice::from_ref(&subscriber))
        .await
        .unwrap();
    assert!(created.all_ok());
    assert_eq!(created.results[0].new_id, Some(42));
    assert_eq!(created.results[0].new_object_id.as_deref(), Some("guid-1"));
    assert_eq!(
        created.results[0]
            .object
            .as_ref()
            .and_then(|o| o.get("SubscriberKey")),
        Some("k1")
    );
    assert!(soap.delete(&[subscriber]).await.unwrap().all_ok());
    let performed = soap
        .perform(
            "start",
            &[SoapObject::new("ImportDefinition").with("CustomerKey", "imp")],
        )
        .await
        .unwrap();
    assert_eq!(
        performed.results[0].status_message.as_deref(),
        Some("Started")
    );
}

#[tokio::test]
async fn a_data_extension_delete_sends_keys() {
    let server = server_with_token(1).await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .and(header("SOAPAction", "Delete"))
        .and(body_string_contains(r#"<Objects xsi:type="DataExtensionObject"><CustomerKey>Members</CustomerKey><Keys><Key><Name>Email</Name><Value>a@x.io</Value></Key></Keys></Objects>"#))
        .respond_with(xml_response(
            200,
            r"<DeleteResponse><Results><StatusCode>OK</StatusCode></Results><OverallStatus>OK</OverallStatus></DeleteResponse>",
        ))
        .expect(1)
        .mount(&server)
        .await;

    let client = client(&server);
    let row = SoapObject::data_extension_row("Members", [("Email", "a@x.io")]);
    assert!(client.soap().delete(&[row]).await.unwrap().all_ok());
}

#[tokio::test]
async fn describe_lists_properties() {
    let server = server_with_token(1).await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .and(header("SOAPAction", "Describe"))
        .and(body_string_contains("<ObjectType>Subscriber</ObjectType>"))
        .respond_with(xml_response(
            200,
            r"<DefinitionResponseMsg><ObjectDefinition><ObjectType>Subscriber</ObjectType><IsRetrievable>true</IsRetrievable><Properties><Name>EmailAddress</Name><DataType>String</DataType><IsRetrievable>true</IsRetrievable><IsUpdatable>true</IsUpdatable><IsCreatable>true</IsCreatable><IsRequired>true</IsRequired></Properties><Properties><Name>Secret</Name><IsRetrievable>false</IsRetrievable></Properties></ObjectDefinition></DefinitionResponseMsg>",
        ))
        .mount(&server)
        .await;

    let definition = client(&server).soap().describe("Subscriber").await.unwrap();
    assert_eq!(definition.object_type, "Subscriber");
    assert!(definition.is_retrievable);
    assert_eq!(definition.retrievable_properties(), ["EmailAddress"]);
    assert_eq!(
        definition.properties[0].data_type.as_deref(),
        Some("String")
    );
    assert!(definition.properties[0].is_required);
}

#[tokio::test]
async fn an_expired_token_is_dropped_and_the_call_retried_once() {
    let server = server_with_token(2).await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .respond_with(xml_response(
            500,
            "<soap:Fault><faultcode>soap:Client</faultcode><faultstring>Login Failed</faultstring></soap:Fault>",
        ))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .respond_with(xml_response(
            200,
            "<RetrieveResponseMsg><OverallStatus>OK</OverallStatus></RetrieveResponseMsg>",
        ))
        .mount(&server)
        .await;

    let page = client(&server)
        .soap()
        .retrieve(&RetrieveRequest::new("Subscriber", ["SubscriberKey"]))
        .await
        .unwrap();
    assert!(!page.more_data_available());
    assert_eq!(page.results.len(), 0);
}

#[tokio::test]
async fn faults_error_statuses_and_bad_xml_are_errors() {
    let server = server_with_token(1).await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .and(body_string_contains("Bogus"))
        .respond_with(xml_response(
            500,
            "<soap:Fault><faultcode>soap:Client</faultcode><faultstring>Unable to find type Bogus</faultstring></soap:Fault>",
        ))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .and(body_string_contains("Subscriber"))
        .respond_with(xml_response(
            200,
            "<RetrieveResponseMsg><OverallStatus>Error: The Request Property(s) Nope do not match</OverallStatus><RequestID>r9</RequestID></RetrieveResponseMsg>",
        ))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .and(header("SOAPAction", "Create"))
        .respond_with(xml_response(
            200,
            "<CreateResponse><OverallStatus>Error: bad</OverallStatus></CreateResponse>",
        ))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .and(header("SOAPAction", "Describe"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<a><b></a>"))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .and(header("SOAPAction", "Perform"))
        .respond_with(ResponseTemplate::new(503).set_body_string("down"))
        .mount(&server)
        .await;

    let client = client(&server);
    let soap = client.soap();
    let fault = soap
        .retrieve(&RetrieveRequest::new("Bogus", ["X"]))
        .await
        .unwrap_err();
    assert!(
        matches!(&fault, MarketingCloudError::Api { status: 500, error_code: Some(code), message, .. } if code == "soap:Client" && message.contains("Bogus"))
    );

    let status = soap
        .retrieve(&RetrieveRequest::new("Subscriber", ["Nope"]))
        .await
        .unwrap_err();
    assert!(
        matches!(&status, MarketingCloudError::Api { error_code: Some(code), request_id: Some(id), .. } if code == "SOAP_ERROR" && id == "r9")
    );

    let create = soap.create(&[SoapObject::new("List")]).await.unwrap_err();
    assert!(
        matches!(create, MarketingCloudError::Api { error_code: Some(ref c), .. } if c == "SOAP_ERROR")
    );

    let describe = soap.describe("Subscriber").await.unwrap_err();
    assert!(
        matches!(describe, MarketingCloudError::Api { error_code: Some(ref c), .. } if c == "INVALID_XML")
    );

    let perform = soap
        .perform("start", &[SoapObject::new("X")])
        .await
        .unwrap_err();
    assert!(matches!(
        perform,
        MarketingCloudError::Api { status: 503, .. }
    ));
}

#[tokio::test]
async fn invalid_input_sends_nothing() {
    let server = server_with_token(0).await;
    let client = client(&server);
    let soap = client.soap().for_business_unit("999");
    let invalid = |r: Result<SaveResponse>| matches!(r, Err(MarketingCloudError::Configuration(_)));
    assert!(invalid(soap.create(&[]).await));
    assert!(invalid(
        soap.create(&[SoapObject::nested().with("A", "b")]).await
    ));
    assert!(invalid(soap.update(&[SoapObject::new("Bad Type")]).await));
    assert!(invalid(
        soap.delete(&[SoapObject::new("List").with("a><b", "x")])
            .await
    ));
    assert!(invalid(
        soap.perform("st art", &[SoapObject::new("X")]).await
    ));
    assert!(matches!(
        soap.retrieve(&RetrieveRequest::new("Subscriber", Vec::<String>::new()))
            .await,
        Err(MarketingCloudError::Configuration(_))
    ));
    assert!(matches!(
        soap.retrieve(&RetrieveRequest::new(" ", ["A"])).await,
        Err(MarketingCloudError::Configuration(_))
    ));
    assert!(matches!(
        soap.describe("a b").await,
        Err(MarketingCloudError::Configuration(_))
    ));
    assert!(matches!(
        soap.raw("<x>", "").await,
        Err(MarketingCloudError::Configuration(_))
    ));
}

#[tokio::test]
async fn raw_returns_the_response_and_business_units_get_their_own_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v2/token"))
        .and(body_string_contains("\"account_id\":\"999\""))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "bu-token",
            "expires_in": 1080,
            "soap_instance_url": server.uri(),
            "rest_instance_url": format!("{}/", server.uri()),
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .and(header("SOAPAction", "Schedule"))
        .and(body_string_contains("bu-token"))
        .respond_with(xml_response(
            200,
            "<ScheduleResponseMsg><OverallStatus>OK</OverallStatus></ScheduleResponseMsg>",
        ))
        .mount(&server)
        .await;

    let text = client(&server)
        .soap()
        .for_business_unit("999")
        .raw("Schedule", "<ScheduleRequestMsg/>")
        .await
        .unwrap();
    assert!(text.contains("ScheduleResponseMsg"));
}

#[tokio::test]
async fn retrieved_values_keep_their_whitespace() {
    let server = server_with_token(1).await;
    Mock::given(method("POST"))
        .and(path("/Service.asmx"))
        .and(header("SOAPAction", "Retrieve"))
        .respond_with(xml_response(
            200,
            r#"<RetrieveResponseMsg><OverallStatus> OK </OverallStatus><RequestID>req-1</RequestID><Results xsi:type="DataExtensionObject"><Properties><Property><Name>Note</Name><Value>  customer text  </Value></Property><Property><Name>Raw</Name><Value><![CDATA[ a<b ]]></Value></Property></Properties></Results></RetrieveResponseMsg>"#,
        ))
        .expect(1)
        .mount(&server)
        .await;

    let request = RetrieveRequest::data_extension("Members", ["Note", "Raw"]);
    let page = client(&server).soap().retrieve(&request).await.unwrap();
    let properties = page.results[0].properties();
    assert_eq!(
        properties.get("Note").map(String::as_str),
        Some("  customer text  ")
    );
    assert_eq!(properties.get("Raw").map(String::as_str), Some(" a<b "));
}
