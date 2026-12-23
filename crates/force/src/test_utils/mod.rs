pub mod mock_auth;
pub mod mock_describe;
pub mod must;

/// Builds a `SalesforceId` from a test literal.
pub fn sf_id(id: &str) -> crate::types::SalesforceId {
    use must::Must;
    crate::types::SalesforceId::new(id).must()
}
