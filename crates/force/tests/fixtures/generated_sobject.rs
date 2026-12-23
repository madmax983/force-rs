/// Store__c
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, force::SObject)]
#[force(object = "Store__c")]
pub struct StoreC {
    /// Id
    #[serde(rename = "Id")]
    pub id: String,
    /// Revenue__c
    #[serde(rename = "Revenue__c")]
    pub revenue__c: Option<f64>,
}
