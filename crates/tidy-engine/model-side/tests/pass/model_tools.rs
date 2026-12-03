// What a model surface does: list the tools and call each one through JSON. It compiles without
// `human-gate`, so the failures in `tests/ui` come from the gate.
#[allow(dead_code)]
async fn every_tool<D: tidy_core::Device>(tools: &tidy_engine::ModelTools<D>) {
    for spec in tidy_engine::ModelTools::<D>::specs() {
        let _ = tools.call(spec.name, serde_json::Value::Null).await;
    }
    let _ = tools.read_layout().await;
    let _ = tools.list_backups();
    let _ = tools.annotations();
}

fn main() {
    let names: Vec<&str> = tidy_engine::ModelTools::<()>::specs()
        .iter()
        .map(|s| s.name)
        .collect();
    assert!(names.contains(&"request_apply"));
}
