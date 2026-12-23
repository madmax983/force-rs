/// Store__c
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, force::SObject)]
#[force(object = "Store__c")]
pub struct StoreC {
    /// Id
    #[serde(rename = "Id")]
    pub id: String,
    /// Region__c
    #[serde(rename = "Region__c")]
    #[force(create_only)]
    pub region__c: String,
    /// Revenue__c
    #[serde(rename = "Revenue__c")]
    pub revenue__c: Option<f64>,
    /// Total__c
    #[serde(rename = "Total__c")]
    #[force(read_only)]
    pub total__c: Option<f64>,
}
