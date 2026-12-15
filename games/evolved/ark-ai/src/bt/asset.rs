//! UE 4.5 `UBehaviorTree` cooked asset model and package decoder (`ark-package`).
//!
//! Decodes real cooked ASE Behavior Trees (`Dino_BT.uasset`, `DinoSeek_BT.uasset`,
//! `DinoAttack_BT.uasset`, `DinoFlee_BT.uasset`, etc.): composites (`Selector`, `Sequence`,
//! `SimpleParallel`), decorators (`Blackboard`, `TimeLimit`, `Cooldown`, `ForceSuccess`, `Loop`,
//! Blueprint custom decorators), `FBTDecoratorLogic` boolean ops, services, and tasks (`MoveTo`,
//! `MoveDirectlyToward`, `Wait`, `RunBehavior`, `RotateToFaceBBEntry`, `RunEQS`, custom tasks).

use std::collections::HashMap;

use ark_package::{
    Package, PackageIndex,
    props::{Props, Value},
};
use ue_archive::tagged::Tag;

use super::blackboard::resolve_object_name;

/// Node handle within a [`BehaviorTreeAsset`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BtNodeId(pub usize);

/// `EBTFlowAbortMode::Type` in UE 4.5.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlowAbortMode {
    #[default]
    None,
    LowerPriority,
    Self_,
    Both,
}

impl FlowAbortMode {
    pub fn aborts_self(self) -> bool {
        matches!(self, FlowAbortMode::Self_ | FlowAbortMode::Both)
    }

    pub fn aborts_lower_priority(self) -> bool {
        matches!(self, FlowAbortMode::LowerPriority | FlowAbortMode::Both)
    }

    fn from_enum_str(s: &str) -> Self {
        let tail = s.rsplit("::").next().unwrap_or(s);
        match tail {
            "LowerPriority" => Self::LowerPriority,
            "Self" => Self::Self_,
            "Both" => Self::Both,
            _ => Self::None,
        }
    }
}

/// `EBTBlackboardRestart::Type` in UE 4.5.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlackboardNotifyObserver {
    #[default]
    ResultChange,
    ValueChange,
}

impl BlackboardNotifyObserver {
    fn from_enum_str(s: &str) -> Self {
        let tail = s.rsplit("::").next().unwrap_or(s);
        match tail {
            "ValueChange" => Self::ValueChange,
            _ => Self::ResultChange,
        }
    }
}

/// `EBTParallelMode::Type` for `UBTComposite_SimpleParallel`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ParallelFinishMode {
    #[default]
    AbortBackground,
    WaitForBackground,
}

/// Comparison operator for `UBTDecorator_Blackboard`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlackboardOp {
    /// Basic key operations (`EBasicKeyOperation`: 0 = Set, 1 = NotSet).
    #[default]
    IsSet,
    IsNotSet,
    /// Arithmetic key operations (`EArithmeticKeyOperation`).
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    /// Text key operations (`ETextKeyOperation`).
    TextEqual,
    TextNotEqual,
    TextContain,
    TextNotContain,
}

/// `FBTDecoratorLogic` (`EBTDecoratorLogic::Type`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecoratorLogicOp {
    Test(u16),
    And(u16),
    Or(u16),
    Not,
}

/// Composite branch node kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompositeKind {
    Selector,
    Sequence,
    SimpleParallel { finish_mode: ParallelFinishMode },
}

/// One child edge of a [`CompositeNode`] (`FBTCompositeChild`).
#[derive(Clone, Debug, PartialEq)]
pub struct CompositeChild {
    pub child: BtNodeId,
    pub decorators: Vec<DecoratorNode>,
    pub decorator_ops: Vec<DecoratorLogicOp>,
}

/// Composite node (`UBTCompositeNode`).
#[derive(Clone, Debug, PartialEq)]
pub struct CompositeNode {
    pub name: String,
    pub kind: CompositeKind,
    pub children: Vec<CompositeChild>,
    pub services: Vec<ServiceNode>,
}

/// Decorator condition/wrapper node (`UBTDecorator`).
#[derive(Clone, Debug, PartialEq)]
pub struct DecoratorNode {
    pub name: String,
    pub flow_abort_mode: FlowAbortMode,
    pub inverse_condition: bool,
    pub kind: DecoratorKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DecoratorKind {
    Blackboard {
        key: String,
        op: BlackboardOp,
        int_value: i32,
        float_value: f32,
        string_value: String,
        notify_observer: BlackboardNotifyObserver,
    },
    TimeLimit {
        time_limit_s: f32,
        time_limit_key: Option<String>,
    },
    Cooldown {
        cooldown_s: f32,
        cooldown_key: Option<String>,
    },
    ForceSuccess,
    Loop {
        num_loops: i32,
        infinite: bool,
    },
    /// Blueprint / C++ custom decorator (`Attacking_DR_C`, `IsBaby_BT_C`, `NotWithinDistance_C`, etc.).
    Custom {
        class_name: String,
        params: HashMap<String, String>,
    },
}

/// Periodic service attached to a composite or task (`UBTService`).
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceNode {
    pub name: String,
    pub class_name: String,
    pub interval_s: f32,
    pub random_deviation_s: f32,
    pub notify_on_search: bool,
    pub params: HashMap<String, String>,
}

/// Leaf task node (`UBTTaskNode`).
#[derive(Clone, Debug, PartialEq)]
pub struct TaskNode {
    pub name: String,
    pub kind: TaskKind,
    pub services: Vec<ServiceNode>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TaskKind {
    MoveTo {
        target_key: String,
        acceptable_radius: f32,
        acceptable_radius_key: Option<String>,
        direct_move: bool,
    },
    Wait {
        wait_time_s: f32,
        random_deviation_s: f32,
    },
    RunBehavior {
        subtree_name: String,
        controller_property: Option<String>,
    },
    RotateToFace {
        target_key: String,
        precision_deg: f32,
    },
    RunEqs {
        query_name: String,
        result_key: String,
    },
    Custom {
        class_name: String,
        params: HashMap<String, String>,
    },
}

/// Either a composite or a task node inside [`BehaviorTreeAsset::nodes`].
#[derive(Clone, Debug, PartialEq)]
pub enum BtNode {
    Composite(CompositeNode),
    Task(TaskNode),
}

impl BtNode {
    pub fn name(&self) -> &str {
        match self {
            BtNode::Composite(c) => &c.name,
            BtNode::Task(t) => &t.name,
        }
    }
}

/// Complete UE 4.5 Behavior Tree asset.
#[derive(Clone, Debug, PartialEq)]
pub struct BehaviorTreeAsset {
    pub name: String,
    pub blackboard_name: Option<String>,
    pub root: BtNodeId,
    pub root_decorators: Vec<DecoratorNode>,
    pub root_decorator_ops: Vec<DecoratorLogicOp>,
    pub nodes: Vec<BtNode>,
}

impl BehaviorTreeAsset {
    /// Decodes a `UBehaviorTree` export and its entire node graph directly from a cooked `.uasset`
    /// package via `ark-package`.
    pub fn from_package(pkg: &Package, file_bytes: &[u8]) -> Result<Self, String> {
        let bt_exp = pkg
            .exports
            .iter()
            .find(|e| pkg.class_of(e).eq_ignore_ascii_case("BehaviorTree"))
            .ok_or("no BehaviorTree export found in package")?;

        let bt_props = read_export_props(pkg, file_bytes, bt_exp)?;
        let mut root_idx: PackageIndex = 0;
        let mut blackboard_name = None;
        let mut root_dec_indices = Vec::new();
        let mut root_dec_ops = Vec::new();

        for p in &bt_props.props {
            let pname = pkg.name(p.name);
            match (pname.as_str(), &p.value) {
                ("RootNode", Value::Object(idx)) => root_idx = *idx,
                ("BlackboardAsset", Value::Object(idx)) if *idx != 0 => {
                    blackboard_name = Some(resolve_object_name(pkg, *idx));
                }
                ("RootDecorators", Value::Array(items)) => {
                    for it in items {
                        if let Value::Object(i) = it {
                            root_dec_indices.push(*i);
                        }
                    }
                }
                ("RootDecoratorOps", Value::Array(items)) => {
                    root_dec_ops = decode_decorator_ops(pkg, items);
                }
                _ => {}
            }
        }
        if root_idx <= 0 {
            return Err("BehaviorTree export has null RootNode".into());
        }

        let mut nodes = Vec::new();
        let mut export_to_node: HashMap<PackageIndex, BtNodeId> = HashMap::new();
        let root = decode_node_export(pkg, file_bytes, root_idx, &mut nodes, &mut export_to_node)?;
        let mut root_decorators = Vec::new();
        for di in root_dec_indices {
            if let Some(d) = decode_decorator_export(pkg, file_bytes, di)? {
                root_decorators.push(d);
            }
        }

        Ok(Self {
            name: pkg.name(bt_exp.object_name),
            blackboard_name,
            root,
            root_decorators,
            root_decorator_ops: root_dec_ops,
            nodes,
        })
    }

    pub fn node(&self, id: BtNodeId) -> &BtNode {
        &self.nodes[id.0]
    }
}

fn read_export_props(pkg: &Package, file_bytes: &[u8], exp: &ark_package::Export) -> Result<Props, String> {
    let data = pkg.export_data(file_bytes, exp)?;
    let body = pkg.read_body(data, exp.class, exp.object_flags)?;
    body.props.ok_or_else(|| format!("export {} has no tagged properties", pkg.name(exp.object_name)))
}

fn decode_node_export(
    pkg: &Package,
    file_bytes: &[u8],
    exp_idx: PackageIndex,
    nodes: &mut Vec<BtNode>,
    cache: &mut HashMap<PackageIndex, BtNodeId>,
) -> Result<BtNodeId, String> {
    if let Some(&id) = cache.get(&exp_idx) {
        return Ok(id);
    }
    if exp_idx <= 0 {
        return Err(format!("invalid node export index {exp_idx}"));
    }
    let exp = pkg
        .exports
        .get((exp_idx - 1) as usize)
        .ok_or_else(|| format!("export index {exp_idx} out of range"))?;
    let cls = pkg.class_of(exp);
    let props = read_export_props(pkg, file_bytes, exp)?;
    let node_name = prop_str(pkg, &props, "NodeName").unwrap_or_else(|| pkg.name(exp.object_name));

    let is_composite = matches!(
        cls.as_str(),
        "BTComposite_Selector" | "BTComposite_Sequence" | "BTComposite_SimpleParallel"
    );

    if is_composite {
        let kind = match cls.as_str() {
            "BTComposite_Selector" => CompositeKind::Selector,
            "BTComposite_Sequence" => CompositeKind::Sequence,
            "BTComposite_SimpleParallel" => {
                let fm = prop_enum_str(pkg, &props, "FinishMode")
                    .map(|s| {
                        if s.contains("Delayed") || s.contains("Wait") {
                            ParallelFinishMode::WaitForBackground
                        } else {
                            ParallelFinishMode::AbortBackground
                        }
                    })
                    .unwrap_or(ParallelFinishMode::AbortBackground);
                CompositeKind::SimpleParallel { finish_mode: fm }
            }
            _ => CompositeKind::Selector,
        };

        let id = BtNodeId(nodes.len());
        cache.insert(exp_idx, id);
        nodes.push(BtNode::Composite(CompositeNode {
            name: node_name.clone(),
            kind,
            children: Vec::new(),
            services: Vec::new(),
        }));

        let mut children = Vec::new();
        let mut services = Vec::new();
        for p in &props.props {
            let pname = pkg.name(p.name);
            match (pname.as_str(), &p.value) {
                ("Children", Value::Array(items)) => {
                    for it in items {
                        if let Value::Struct(child_props) = it {
                            let mut child_comp = 0i32;
                            let mut child_task = 0i32;
                            let mut decs = Vec::new();
                            let mut dec_ops = Vec::new();
                            for cp in &child_props.props {
                                let cpname = pkg.name(cp.name);
                                match (cpname.as_str(), &cp.value) {
                                    ("ChildComposite", Value::Object(i)) => child_comp = *i,
                                    ("ChildTask", Value::Object(i)) => child_task = *i,
                                    ("Decorators", Value::Array(d_items)) => {
                                        for di in d_items {
                                            if let Value::Object(oid) = di
                                                && let Some(d) = decode_decorator_export(pkg, file_bytes, *oid)?
                                            {
                                                decs.push(d);
                                            }
                                        }
                                    }
                                    ("DecoratorOps", Value::Array(op_items)) => {
                                        dec_ops = decode_decorator_ops(pkg, op_items);
                                    }
                                    _ => {}
                                }
                            }
                            let target = if child_comp > 0 { child_comp } else { child_task };
                            if target > 0 {
                                let child_id = decode_node_export(pkg, file_bytes, target, nodes, cache)?;
                                children.push(CompositeChild {
                                    child: child_id,
                                    decorators: decs,
                                    decorator_ops: dec_ops,
                                });
                            }
                        }
                    }
                }
                ("Services", Value::Array(items)) => {
                    for it in items {
                        if let Value::Object(sid) = it
                            && let Some(s) = decode_service_export(pkg, file_bytes, *sid)?
                        {
                            services.push(s);
                        }
                    }
                }
                _ => {}
            }
        }

        if let BtNode::Composite(c) = &mut nodes[id.0] {
            c.children = children;
            c.services = services;
        }
        Ok(id)
    } else {
        let mut services = Vec::new();
        for p in &props.props {
            if pkg.name(p.name) == "Services"
                && let Value::Array(items) = &p.value
            {
                for it in items {
                    if let Value::Object(sid) = it
                        && let Some(s) = decode_service_export(pkg, file_bytes, *sid)?
                    {
                        services.push(s);
                    }
                }
            }
        }

        let kind = match cls.as_str() {
            "BTTask_MoveTo" | "BTTask_MoveDirectlyToward" => TaskKind::MoveTo {
                target_key: prop_bb_key(pkg, &props, "BlackboardKey").unwrap_or_default(),
                acceptable_radius: prop_f32(pkg, &props, "AcceptableRadius").unwrap_or(50.0),
                acceptable_radius_key: prop_bb_key(pkg, &props, "AcceptableRadiusKey"),
                direct_move: cls == "BTTask_MoveDirectlyToward",
            },
            "BTTask_Wait" => TaskKind::Wait {
                wait_time_s: prop_f32(pkg, &props, "WaitTime").unwrap_or(1.0),
                random_deviation_s: prop_f32(pkg, &props, "RandomDeviation").unwrap_or(0.0),
            },
            "BTTask_RunBehavior" => TaskKind::RunBehavior {
                subtree_name: prop_obj_name(pkg, &props, "BehaviorAsset").unwrap_or_default(),
                controller_property: prop_str(pkg, &props, "ControllerProperty"),
            },
            "BTTask_RotateToFaceBBEntry" => TaskKind::RotateToFace {
                target_key: prop_bb_key(pkg, &props, "BlackboardKey").unwrap_or_default(),
                precision_deg: prop_f32(pkg, &props, "Precision").unwrap_or(10.0),
            },
            "BTTask_RunEQSQuery" => TaskKind::RunEqs {
                query_name: prop_obj_name(pkg, &props, "QueryTemplate").unwrap_or_else(|| node_name.clone()),
                result_key: prop_bb_key(pkg, &props, "BlackboardKey").unwrap_or_default(),
            },
            _ => TaskKind::Custom {
                class_name: cls,
                params: collect_custom_params(pkg, &props),
            },
        };

        let id = BtNodeId(nodes.len());
        cache.insert(exp_idx, id);
        nodes.push(BtNode::Task(TaskNode { name: node_name, kind, services }));
        Ok(id)
    }
}

fn decode_decorator_export(
    pkg: &Package,
    file_bytes: &[u8],
    exp_idx: PackageIndex,
) -> Result<Option<DecoratorNode>, String> {
    if exp_idx <= 0 {
        return Ok(None);
    }
    let Some(exp) = pkg.exports.get((exp_idx - 1) as usize) else {
        return Ok(None);
    };
    let cls = pkg.class_of(exp);
    let props = read_export_props(pkg, file_bytes, exp)?;
    let name = prop_str(pkg, &props, "NodeName").unwrap_or_else(|| pkg.name(exp.object_name));
    let flow_abort_mode = prop_enum_str(pkg, &props, "FlowAbortMode")
        .map(|s| FlowAbortMode::from_enum_str(&s))
        .unwrap_or(FlowAbortMode::None);
    let inverse_condition = prop_bool(pkg, &props, "bInverseCondition").unwrap_or(false);

    let kind = match cls.as_str() {
        "BTDecorator_Blackboard" => {
            let key = prop_bb_key(pkg, &props, "BlackboardKey").unwrap_or_default();
            let op_byte = prop_byte(pkg, &props, "OperationType").unwrap_or(0);
            let int_value = prop_i32(pkg, &props, "IntValue").unwrap_or(0);
            let float_value = prop_f32(pkg, &props, "FloatValue").unwrap_or(0.0);
            let string_value = prop_str(pkg, &props, "StringValue").unwrap_or_default();
            let desc = prop_str(pkg, &props, "CachedDescription").unwrap_or_default();
            let notify_observer = prop_enum_str(pkg, &props, "NotifyObserver")
                .map(|s| BlackboardNotifyObserver::from_enum_str(&s))
                .unwrap_or(BlackboardNotifyObserver::ResultChange);

            let op = infer_blackboard_op(op_byte, &desc, &string_value);
            DecoratorKind::Blackboard {
                key,
                op,
                int_value,
                float_value,
                string_value,
                notify_observer,
            }
        }
        "BTDecorator_TimeLimit" => DecoratorKind::TimeLimit {
            time_limit_s: prop_f32(pkg, &props, "TimeLimit").unwrap_or(5.0),
            time_limit_key: prop_bb_key(pkg, &props, "TimeLimitKey"),
        },
        "BTDecorator_Cooldown" => DecoratorKind::Cooldown {
            cooldown_s: prop_f32(pkg, &props, "CoolDownTime").unwrap_or(5.0),
            cooldown_key: prop_bb_key(pkg, &props, "CoolDownTimeKey"),
        },
        "BTDecorator_ForceSuccess" => DecoratorKind::ForceSuccess,
        "BTDecorator_Loop" => DecoratorKind::Loop {
            num_loops: prop_i32(pkg, &props, "NumLoops").unwrap_or(3),
            infinite: prop_bool(pkg, &props, "bInfiniteLoop").unwrap_or(false),
        },
        _ => DecoratorKind::Custom {
            class_name: cls,
            params: collect_custom_params(pkg, &props),
        },
    };

    Ok(Some(DecoratorNode { name, flow_abort_mode, inverse_condition, kind }))
}

fn infer_blackboard_op(op_byte: u8, cached_desc: &str, string_val: &str) -> BlackboardOp {
    let lower = cached_desc.to_ascii_lowercase();
    if lower.contains("notset") || lower.contains("not set") {
        return BlackboardOp::IsNotSet;
    }
    if lower.contains("is set") {
        return BlackboardOp::IsSet;
    }
    if lower.contains("contains") {
        return if lower.contains("not") { BlackboardOp::TextNotContain } else { BlackboardOp::TextContain };
    }
    if !string_val.is_empty() {
        return match op_byte {
            0 => BlackboardOp::TextEqual,
            1 => BlackboardOp::TextNotEqual,
            2 => BlackboardOp::TextContain,
            3 => BlackboardOp::TextNotContain,
            _ => BlackboardOp::TextEqual,
        };
    }
    if lower.contains("<=") {
        return BlackboardOp::LessOrEqual;
    }
    if lower.contains(">=") {
        return BlackboardOp::GreaterOrEqual;
    }
    if lower.contains('<') {
        return BlackboardOp::Less;
    }
    if lower.contains('>') {
        return BlackboardOp::Greater;
    }
    if lower.contains("!=") || lower.contains("not equal") {
        return BlackboardOp::NotEqual;
    }
    if lower.contains("==") || lower.contains("equal") {
        return BlackboardOp::Equal;
    }
    match op_byte {
        0 => BlackboardOp::IsSet,
        1 => BlackboardOp::IsNotSet,
        2 => BlackboardOp::Less,
        3 => BlackboardOp::LessOrEqual,
        4 => BlackboardOp::Greater,
        5 => BlackboardOp::GreaterOrEqual,
        _ => BlackboardOp::IsSet,
    }
}

fn decode_service_export(
    pkg: &Package,
    file_bytes: &[u8],
    exp_idx: PackageIndex,
) -> Result<Option<ServiceNode>, String> {
    if exp_idx <= 0 {
        return Ok(None);
    }
    let Some(exp) = pkg.exports.get((exp_idx - 1) as usize) else {
        return Ok(None);
    };
    let cls = pkg.class_of(exp);
    let props = read_export_props(pkg, file_bytes, exp)?;
    let name = prop_str(pkg, &props, "NodeName").unwrap_or_else(|| pkg.name(exp.object_name));
    let interval_s = prop_f32(pkg, &props, "Interval").unwrap_or(0.5);
    let random_deviation_s = prop_f32(pkg, &props, "RandomDeviation").unwrap_or(0.1);
    let notify_on_search = prop_bool(pkg, &props, "bNotifyOnSearch").unwrap_or(false);
    let params = collect_custom_params(pkg, &props);
    Ok(Some(ServiceNode {
        name,
        class_name: cls,
        interval_s,
        random_deviation_s,
        notify_on_search,
        params,
    }))
}

fn decode_decorator_ops(pkg: &Package, items: &[Value]) -> Vec<DecoratorLogicOp> {
    let mut out = Vec::new();
    for it in items {
        if let Value::Struct(ps) = it {
            let op_str = prop_enum_str(pkg, ps, "Operation").unwrap_or_default();
            let num = prop_u16(pkg, ps, "Number").unwrap_or(0);
            let tail = op_str.rsplit("::").next().unwrap_or(&op_str);
            let op = match tail {
                "And" => DecoratorLogicOp::And(num),
                "Or" => DecoratorLogicOp::Or(num),
                "Not" => DecoratorLogicOp::Not,
                _ => DecoratorLogicOp::Test(num),
            };
            out.push(op);
        }
    }
    out
}

fn prop_str(pkg: &Package, props: &Props, name: &str) -> Option<String> {
    props.props.iter().find(|p| pkg.name(p.name) == name).and_then(|p| match &p.value {
        Value::Str(s) => Some(s.to_string_lossy()),
        Value::Name(n) => Some(pkg.name(*n)),
        _ => None,
    })
}

fn prop_enum_str(pkg: &Package, props: &Props, name: &str) -> Option<String> {
    props.props.iter().find(|p| pkg.name(p.name) == name).and_then(|p| match &p.value {
        Value::Enum(n) | Value::Name(n) => Some(pkg.name(*n)),
        _ => None,
    })
}

fn prop_byte(pkg: &Package, props: &Props, name: &str) -> Option<u8> {
    props.props.iter().find(|p| pkg.name(p.name) == name).and_then(|p| match p.value {
        Value::Byte(b) => Some(b),
        _ => None,
    })
}

fn prop_bool(pkg: &Package, props: &Props, name: &str) -> Option<bool> {
    props.props.iter().find(|p| pkg.name(p.name) == name).and_then(|p| match p.tag {
        Tag::Bool(b) => Some(b != 0),
        _ => None,
    })
}

fn prop_i32(pkg: &Package, props: &Props, name: &str) -> Option<i32> {
    props.props.iter().find(|p| pkg.name(p.name) == name).and_then(|p| match p.value {
        Value::I32(v) => Some(v),
        _ => None,
    })
}

fn prop_u16(pkg: &Package, props: &Props, name: &str) -> Option<u16> {
    props.props.iter().find(|p| pkg.name(p.name) == name).and_then(|p| match p.value {
        Value::U16(v) => Some(v),
        Value::I32(v) => u16::try_from(v).ok(),
        _ => None,
    })
}

fn prop_f32(pkg: &Package, props: &Props, name: &str) -> Option<f32> {
    props.props.iter().find(|p| pkg.name(p.name) == name).and_then(|p| match p.value {
        Value::F32(bits) => Some(f32::from_bits(bits)),
        _ => None,
    })
}

fn prop_obj_name(pkg: &Package, props: &Props, name: &str) -> Option<String> {
    props.props.iter().find(|p| pkg.name(p.name) == name).and_then(|p| match p.value {
        Value::Object(idx) if idx != 0 => Some(resolve_object_name(pkg, idx)),
        _ => None,
    })
}

fn prop_bb_key(pkg: &Package, props: &Props, name: &str) -> Option<String> {
    props.props.iter().find(|p| pkg.name(p.name) == name).and_then(|p| match &p.value {
        Value::Struct(sp) => prop_str(pkg, sp, "SelectedKeyName"),
        _ => None,
    })
}

fn collect_custom_params(pkg: &Package, props: &Props) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for p in &props.props {
        let pname = pkg.name(p.name);
        if matches!(
            pname.as_str(),
            "TreeAsset" | "ParentNode" | "NodeName" | "FlowAbortMode" | "Interval" | "RandomDeviation"
        ) {
            continue;
        }
        let val = match &p.value {
            Value::Bool => match p.tag {
                Tag::Bool(b) => (b != 0).to_string(),
                _ => "false".to_string(),
            },
            Value::Byte(b) => b.to_string(),
            Value::Enum(n) | Value::Name(n) => pkg.name(*n),
            Value::I32(v) => v.to_string(),
            Value::F32(bits) => f32::from_bits(*bits).to_string(),
            Value::Str(s) => s.to_string_lossy(),
            Value::Object(idx) => resolve_object_name(pkg, *idx),
            Value::Struct(sp) => prop_str(pkg, sp, "SelectedKeyName").unwrap_or_default(),
            _ => continue,
        };
        out.insert(pname, val);
    }
    out
}
