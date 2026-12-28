use super::*;
use crate::resources::link_sys::LinkSysStatus;
use serde_json::json;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Local {
    value: String,
}

#[test]
fn serde_preserves_native_and_partitioned_shapes_and_rejects_mixing() {
    let native = ControllerStatus::from(Local { value: "native".into() });
    assert_eq!(
        serde_json::to_value(&native).unwrap(),
        serde_json::json!({"value": "native"})
    );
    assert_eq!(
        serde_json::from_value::<ControllerStatus<Local>>(serde_json::json!({"value": "native"})).unwrap(),
        native
    );

    let partitioned = ControllerStatus::Partitioned(vec![ControllerObservation {
        controller_name: "example.io/controller".into(),
        status: Local {
            value: "partitioned".into(),
        },
    }]);
    let encoded = serde_json::to_value(&partitioned).unwrap();
    assert_eq!(
        encoded,
        serde_json::json!({"controllers": [{
            "controllerName": "example.io/controller",
            "status": {"value": "partitioned"}
        }]})
    );
    assert_eq!(
        serde_json::from_value::<ControllerStatus<Local>>(encoded).unwrap(),
        partitioned
    );
    let mixed = serde_json::from_value::<ControllerStatus<Local>>(serde_json::json!({
        "controllers": [], "value": "mixed"
    }))
    .unwrap();
    assert!(matches!(mixed, ControllerStatus::Opaque(_)));
}

#[test]
fn invalid_status_round_trips_as_opaque_without_losing_nested_data() {
    for input in [
        json!(null),
        json!({"conditions": [], "unknown": {"values": [1, null]}}),
        json!({"controllers": [], "conditions": []}),
        json!({"controllers": [
            {"controllerName": "foreign/a", "status": {}},
            {"controllerName": "foreign/b", "status": {"conditions": [{"type": "Accepted"}]}}
        ]}),
        json!({"controllers": [{"controllerName": "foreign/a", "status": {"unknown": [true, false]}}]}),
    ] {
        let decoded = ControllerStatus::<ConditionsStatus>::deserialize(&input).unwrap();
        assert!(matches!(&decoded, ControllerStatus::Opaque(value) if value == &input));
        assert_eq!(serde_json::to_value(decoded).unwrap(), input);
    }
}

#[test]
fn link_sys_preserves_observations_at_capacity_and_the_entire_input_above_it() {
    let entries: Vec<_> = (0..32)
        .map(|i| json!({"controllerName": format!("foreign/{i}"), "status": {"observedGeneration": i}}))
        .collect();
    let mut input = json!({"controllers": entries});
    let decoded = LinkSysStatus::deserialize(&input).unwrap();
    assert_eq!(decoded.controllers().unwrap().len(), 32);
    assert_eq!(serde_json::to_value(decoded).unwrap(), input);

    input["controllers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"controllerName": "foreign/32", "status": {}}));
    let decoded = LinkSysStatus::deserialize(&input).unwrap();
    assert!(matches!(&decoded, ControllerStatus::Opaque(value) if value == &input));
    assert_eq!(serde_json::to_value(decoded).unwrap(), input);
}

#[test]
fn schema_exposes_only_the_controller_envelope() {
    let schema = schemars::schema_for!(ControllerStatus<Local>);
    let value = serde_json::to_value(schema).unwrap();
    assert!(value["properties"].get("controllers").is_some());
    assert!(value["properties"].get("value").is_none());
}
