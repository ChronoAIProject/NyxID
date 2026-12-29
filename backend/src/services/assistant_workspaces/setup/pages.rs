//! Project only chat inventory. Measure the serialized MCP envelope, including
//! the second layer of escaping. The editor and review retain full rows.
use super::*;
use crate::services::assistant_continuation::canonical_digest;

const MAX_BYTES: usize = 9_600;
const GROUPS: [&str; 9] = [
    "departments",
    "services",
    "agents",
    "agent_services",
    "proposals",
    "organizations",
    "models",
    "skills",
    "machines",
];

fn names(service: &mut Value) {
    if let Some(operations) = service["operations"].as_array_mut() {
        for op in operations {
            *op = op["name"].take();
        }
    }
}

pub(super) fn compact(value: &mut Value) {
    value["hint"] = json!(
        "Use exact names in endpoint_ids. For full IDs and routes call inspect_workspace_setup with service_id. Continue with cursor=next_cursor and the same filters."
    );
    // Only elide exact copies. A specialist can have a different catalog
    // or access to only one of two operations with the same name.
    let mut catalog = value["services"].take();
    let mut grants = Vec::new();
    for agent in value["agents"].as_array_mut().into_iter().flatten() {
        let id = agent["id"].clone();
        if agent["kind"] == "nyxbot" && agent["existing"]["services"] == catalog {
            // The entire catalog already appears at the top level.
            agent["existing"]
                .as_object_mut()
                .unwrap()
                .remove("services");
            agent["existing"]["all_services"] = json!(true);
        } else if let Some(services) = agent
            .get_mut("existing")
            .and_then(|v| v.get_mut("services"))
            .and_then(Value::as_array_mut)
        {
            for service in services {
                let duplicate = catalog
                    .as_array()
                    .is_some_and(|rows| rows.contains(service));
                let Some(operations) = service.as_object_mut().unwrap().remove("operations") else {
                    continue;
                };
                if !duplicate {
                    service["operations_in"] = json!("agent_services");
                    grants.push(
                        json!({"agent_id":id,"service_id":service["id"],"operations":operations}),
                    );
                }
            }
        }
    }
    for service in catalog.as_array_mut().into_iter().flatten() {
        names(service);
        service.as_object_mut().unwrap().remove("all_operations");
    }
    value["services"] = catalog;
    if !grants.is_empty() {
        value["agent_services"] = json!(grants);
        value["hint"] = json!(
            "Match agent_services by agent_id and service_id for existing access. Use exact operation names or IDs. For full setup choices use service_id. Continue with cursor=next_cursor and the same filters."
        );
    }
}

pub(super) fn bytes(value: &Value) -> usize {
    json!({"jsonrpc":"2.0","id":Uuid::nil(),"result":{"content":[{"type":"text","text":value.to_string()}],"isError":false}})
        .to_string()
        .len()
}

fn width(row: &Value) -> usize {
    row["operations"]
        .as_array()
        .map_or(1, |ops| ops.len().max(1))
}

fn metadata(page: &mut Value, start: usize, end: usize, total: usize, snapshot: &str) {
    page["complete"] = json!(end == total);
    page["truncated"] = json!(end < total);
    page["next_cursor"] = json!((end < total).then(|| format!("v1:{snapshot}:{end}")));
    page["offset"] = json!(start);
    page["total"] = json!(total);
}

pub(super) fn page(value: &mut Value, binding: &Value, cursor: Option<&str>) -> Result<Value> {
    let snapshot = canonical_digest(&json!([binding, value]));
    let mut rows = Vec::new();
    let mut total = 0;
    for key in GROUPS {
        if let Some(items) = value.get_mut(key).and_then(Value::as_array_mut) {
            for row in std::mem::take(items) {
                let size = width(&row);
                rows.push((key, total, row));
                total += size;
            }
        }
    }
    let start = match cursor {
        Some(cursor) => cursor
            .strip_prefix(&format!("v1:{snapshot}:"))
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| n > 0 && n < total)
            .ok_or_else(|| schema::issue("cursor", "inventory_changed"))?,
        None => 0,
    };
    // A service may span pages. Count one unit per operation, and one
    // per other row. A partial service always carries its own marker.
    let project = |end: usize| {
        let mut out = value.clone();
        for (key, offset, row) in &rows {
            if *offset >= end {
                break;
            }
            let next = *offset + width(row);
            if next <= start {
                continue;
            }
            let item = if *offset < start || next > end {
                let mut item = row.clone();
                let from = start.saturating_sub(*offset);
                let to = end.min(next) - *offset;
                item["operations"] = json!(&row["operations"].as_array().unwrap()[from..to]);
                item["operations_offset"] = json!(from);
                item["operations_total"] = json!(width(row));
                item["operations_complete"] = json!(false);
                item
            } else {
                row.clone()
            };
            out[*key].as_array_mut().unwrap().push(item);
        }
        metadata(&mut out, start, end, total, &snapshot);
        out
    };
    let full = project(total);
    if bytes(&full) <= MAX_BYTES {
        return Ok(full);
    }
    let mut low = start;
    let mut high = total;
    while low + 1 < high {
        let end = low + (high - low) / 2;
        if bytes(&project(end)) <= MAX_BYTES {
            low = end;
        } else {
            high = end;
        }
    }
    if low == start {
        return Err(schema::issue("inventory", "entry_too_large"));
    }
    Ok(project(low))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_agent_routes_remain_distinct_and_page_without_becoming_setup_choices() {
        let one = json!({"id":"one","name":"read","method":"GET","path":"/one"});
        let two = json!({"id":"two","name":"read","method":"GET","path":"/two"});
        let other: Vec<_> = (0..200).map(|i| json!({"id":i,"name":format!("read_{i}"),"method":"GET","path":format!("/org/{i}")})).collect();
        let mut inventory = json!({
            "services":[{"id":"personal","all_operations":true,"operations":[one,two]}],
            "agents":[{"kind":"specialist","id":"reader","existing":{"services":[
                {"id":"personal","all_operations":false,"operations":[two]},
                {"id":"org","all_operations":true,"operations":other}
            ]}}]
        });
        compact(&mut inventory);
        assert_eq!(inventory["services"].as_array().unwrap().len(), 1);
        assert_eq!(inventory["agent_services"][0]["operations"], json!([two]));
        let mut actual = Vec::new();
        let mut cursor = None;
        loop {
            let result = page(&mut inventory.clone(), &Value::Null, cursor.as_deref()).unwrap();
            assert!(bytes(&result) <= MAX_BYTES);
            for grant in result["agent_services"].as_array().unwrap() {
                assert_eq!(grant["agent_id"], "reader");
                if grant["service_id"] == "org" {
                    actual.extend_from_slice(grant["operations"].as_array().unwrap());
                }
            }
            if result["complete"] == true {
                break;
            }
            cursor = Some(result["next_cursor"].as_str().unwrap().to_string());
        }
        assert_eq!(actual, other);
    }

    #[test]
    fn chat_inventory_40_services_300_operations_and_detail_fit_the_wire_budget() {
        let spec = crate::services::catalog_spec_registry::spec_for_key("github").unwrap();
        let github: Vec<_> = spec["paths"]
            .as_object()
            .unwrap()
            .values()
            .flat_map(|path| path.as_object().unwrap().values())
            .filter_map(|op| op["operationId"].as_str())
            .take(75)
            .collect();
        assert_eq!(github.len(), 75);
        let other = [
            "get_user",
            "list_jobs",
            "get_job",
            "add_task",
            "run_task",
            "get_file",
        ];
        let mut rows = Vec::new();
        for i in 0..40 {
            let names = if i == 0 {
                github.as_slice()
            } else if i <= 30 {
                &other
            } else {
                &other[..5]
            };
            let operations: Vec<_> = names.iter().enumerate().map(|(j,name)| json!({
                "name":name,"id":format!("op_{j:064}"),
                "method":"GET","path":format!("/projects/{{id}}/items/{j}"),"generation":null
            })).collect();
            rows.push(json!({"id":Uuid::new_v4(),"name":format!("Service {i}"),"operations":operations,"all_operations":true}));
        }
        let models = ["nyxagent/chat", "nyxagent/research", "auto", "thinking"]
            .map(|name| json!({"id":name,"name":name}));
        let mut inventory = json!({"services":rows,"agents":[{"id":Uuid::new_v4(),"name":"NyxBot","kind":"nyxbot","mode":"nyxmode","model":"nyxagent/chat","reason":null,"workspaces":[],"ready":true,"existing":{"services":rows,"machines":[],"skills":[],"account_read":true,"mode":"nyxmode","model":"nyxagent/chat"}}],
            "models":models,"skills":[],"organizations":[],"machines":[],"proposals":[],"partial":false,
            "key_request":"nyxid__create_key_request","computer_available":false,"cma_available":false,"cma_incomplete":false});
        compact(&mut inventory);
        let binding = json!(["caller", "chat", "key"]);
        let summary = page(&mut inventory.clone(), &binding, None).unwrap();
        eprintln!(
            "40 services and 300 operations: {} bytes (MCP), {} characters (text)",
            bytes(&summary),
            summary.to_string().chars().count()
        );
        assert_eq!(summary["complete"], true);
        assert_eq!(summary["services"].as_array().unwrap().len(), 40);
        assert_eq!(summary["total"], 305);
        assert_eq!(summary["services"][0]["operations"], json!(github));
        assert!(!summary.to_string().contains("op_"));
        assert!(bytes(&summary) < 10_000);
        let all: Vec<_>=(0..300).map(|j|json!({
            "name":format!("list_資料_{j}"),"id":format!("op_{j:064}"),"method":"GET","path":format!("/items/{j}")})).collect();
        let mut detail = json!({"services":[{"id":"one","name":"Reports","operations":all}]});
        let mut actual = Vec::new();
        let mut cursor = None;
        loop {
            let result = page(&mut detail.clone(), &binding, cursor.as_deref()).unwrap();
            assert!(bytes(&result) < 10_000);
            assert_eq!(result["offset"], actual.len());
            actual.extend_from_slice(result["services"][0]["operations"].as_array().unwrap());
            if result["complete"] == true {
                assert!(result["next_cursor"].is_null());
                break;
            }
            assert_eq!(result["truncated"], true);
            assert_eq!(result["services"][0]["operations_complete"], false);
            cursor = Some(result["next_cursor"].as_str().unwrap().to_string());
        }
        assert_eq!(actual, all);
        let mut large = inventory.clone();
        large["services"][1]["operations"] = json!(vec!["list_documents_with_annotations"; 300]);
        let first = page(&mut large.clone(), &binding, None).unwrap();
        assert!(first["complete"] == false && first["truncated"] == true);
        assert!(bytes(&first) < 10_000);
        let next = page(&mut large, &binding, first["next_cursor"].as_str()).unwrap();
        assert!(next["offset"].as_u64().unwrap() > 0 && bytes(&next) < 10_000);
        assert!(page(&mut detail.clone(), &json!("other"), cursor.as_deref()).is_err());
        detail["services"][0]["name"] = json!("renamed");
        assert!(page(&mut detail, &binding, cursor.as_deref()).is_err());
        inventory["services"][0]["operations"] = json!(["a".repeat(10000)]);
        assert!(page(&mut inventory, &binding, None).is_err());
    }
}
