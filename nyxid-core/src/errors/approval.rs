pub fn wait_failure_details(reason: &str, request_id: &str, review_url: &str) -> serde_json::Value {
    let (code, status, message) = match reason {
        "Approval request expired" => (
            "approval_expired",
            "expired",
            "The approval request expired. Nothing was sent by this call. Ask the owner before requesting approval again.",
        ),
        "Approval request timed out" => (
            "approval_wait_timed_out",
            "unavailable",
            "This call stopped waiting for approval and sent nothing. Check the request in Approvals before requesting another; do not claim a card is still waiting.",
        ),
        "Approval request was rejected" => (
            "approval_denied",
            "rejected",
            "The approval request was denied. Nothing was sent by this call. Do not request it again unless the owner asks.",
        ),
        _ => (
            "approval_unavailable",
            "unavailable",
            "The approval state could not be verified. Nothing was sent by this call; check Approvals before retrying.",
        ),
    };
    serde_json::json!({"error":code,"code":code,"status":status,"request_id":request_id,
        "message":message,"instructions":message,"review_url":review_url})
}
