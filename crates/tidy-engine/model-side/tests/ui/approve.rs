// A model surface tries to approve a request it filed.
async fn approve_my_own_request(
    human: &tidy_engine::HumanTools<(), (), ()>,
    id: &tidy_engine::tools::RequestId,
) {
    let _ = human
        .approve(id, tidy_engine::ApprovalVia::AppSheet)
        .await;
}

fn main() {
    let _ = approve_my_own_request;
}
