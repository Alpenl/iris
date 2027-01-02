//! Host context construction, JSX `createElement` runtime, and semantic control/viewer extraction.
use super::Vm;
use crate::{
    error::{CallbackId, ScriptError, SourceSpan},
    types::{ControlAction, ControlDescriptor, HostBridge, PanelOutput, ViewerBlock, ViewerOutput},
    value::{
        ClosureId, ElemId, JsElement, JsObject, NativeFn, ObjId, UiKind, Value, format_js_number,
    },
};
use std::sync::{Arc, OnceLock};

const MAX_UI_DEPTH: usize = 32;
const CONTROL_ENTRY_BYTES: usize = 64;
const VIEWER_BLOCK_ENTRY_BYTES: usize = 32;
const LAYOUT_ENTRY_BYTES: usize = 24;

struct UiKeys {
    ui_proto: JsObject,
    commands_proto: JsObject,
    media_proto: JsObject,
    resource_proto: JsObject,
    commands: Arc<str>,
    state: Arc<str>,
    media: Arc<str>,
    ui: Arc<str>,
    resource: Arc<str>,
}

fn ui_keys() -> &'static UiKeys {
    static KEYS: OnceLock<UiKeys> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut ui_proto = JsObject::with_capacity(17);
        for (name, func) in [
            ("Button", NativeFn::UiComponent(UiKind::Button)),
            ("Text", NativeFn::UiComponent(UiKind::Text)),
            ("Section", NativeFn::UiComponent(UiKind::Section)),
            ("Row", NativeFn::UiComponent(UiKind::Row)),
            ("Column", NativeFn::UiComponent(UiKind::Column)),
            ("List", NativeFn::UiComponent(UiKind::List)),
            ("Fragment", NativeFn::UiComponent(UiKind::Fragment)),
            ("Toggle", NativeFn::UiComponent(UiKind::Toggle)),
            ("button", NativeFn::UiComponent(UiKind::Button)),
            ("text", NativeFn::UiTextHelper),
            ("list", NativeFn::UiListHelper),
            ("section", NativeFn::UiComponent(UiKind::Section)),
            ("row", NativeFn::UiComponent(UiKind::Row)),
            ("column", NativeFn::UiComponent(UiKind::Column)),
            ("toast", NativeFn::UiToast),
        ] {
            ui_proto.insert_new(Arc::from(name), Value::Native(func));
        }
        let [run, get, set, update, read_text] =
            ["run", "get", "set", "update", "readText"].map(Arc::from);
        UiKeys {
            ui_proto,
            commands_proto: JsObject::from_unique_pairs(&[(
                &run,
                Value::Native(NativeFn::CommandsRun),
            )]),
            media_proto: JsObject::from_unique_pairs(&[
                (&get, Value::Native(NativeFn::MediaGet)),
                (&set, Value::Native(NativeFn::MediaSet)),
                (&update, Value::Native(NativeFn::MediaUpdate)),
            ]),
            resource_proto: JsObject::from_unique_pairs(&[(
                &read_text,
                Value::Native(NativeFn::ResourceReadText),
            )]),
            commands: Arc::from("commands"),
            state: Arc::from("state"),
            media: Arc::from("media"),
            ui: Arc::from("ui"),
            resource: Arc::from("resource"),
        }
    })
}

struct UiWalk {
    text_auto_idx: usize,
    visited: usize,
    output_bytes: usize,
    output_limit: usize,
}

impl UiWalk {
    fn new(output_limit: usize) -> Self {
        Self {
            text_auto_idx: 0,
            visited: 0,
            output_bytes: 0,
            output_limit,
        }
    }

    #[inline]
    fn check_additional(&self, bytes: usize) -> Result<(), ScriptError> {
        if self.output_bytes.saturating_add(bytes) > self.output_limit {
            return Err(ScriptError::HeapLimitExceeded {
                limit: self.output_limit,
            });
        }
        Ok(())
    }

    #[inline]
    fn charge_bytes(&mut self, bytes: usize) -> Result<(), ScriptError> {
        let next = self.output_bytes.saturating_add(bytes);
        if next > self.output_limit {
            return Err(ScriptError::HeapLimitExceeded {
                limit: self.output_limit,
            });
        }
        self.output_bytes = next;
        Ok(())
    }

    #[inline]
    fn alloc_str(&mut self, s: &str) -> Result<String, ScriptError> {
        self.charge_bytes(s.len())?;
        Ok(s.to_owned())
    }
}

fn str_prop<'a>(obj: &'a JsObject, key: &str) -> Option<&'a str> {
    match obj.get(key) {
        Some(Value::String(s)) => Some(s.as_str()),
        _ => None,
    }
}

impl Vm {
    pub(super) fn build_ui_object(
        &mut self,
        include_host_handles: bool,
    ) -> Result<ObjId, ScriptError> {
        let k = ui_keys();
        let mut ui = k.ui_proto.clone();
        if include_host_handles {
            let commands = self.heap.alloc_object(k.commands_proto.clone())?;
            let state = self.build_state_object()?;
            ui.insert_new(k.commands.clone(), Value::Object(commands));
            ui.insert_new(k.state.clone(), Value::Object(state));
        }
        self.heap.alloc_object(ui)
    }

    fn build_state_object(&mut self) -> Result<ObjId, ScriptError> {
        let k = ui_keys();
        let media = self.heap.alloc_object(k.media_proto.clone())?;
        self.heap.alloc_object(JsObject::from_unique_pairs(&[(
            &k.media,
            Value::Object(media),
        )]))
    }

    pub(super) fn build_host_context(&mut self, with_resource: bool) -> Result<Value, ScriptError> {
        let k = ui_keys();
        let commands = Value::Object(self.heap.alloc_object(k.commands_proto.clone())?);
        let state = Value::Object(self.build_state_object()?);
        let ui = Value::Object(self.build_ui_object(false)?);
        let mut obj = JsObject::with_capacity(3 + usize::from(with_resource));
        if with_resource {
            let resource = self.heap.alloc_object(k.resource_proto.clone())?;
            obj.insert_new(k.resource.clone(), Value::Object(resource));
        }
        obj.insert_new(k.ui.clone(), ui);
        obj.insert_new(k.commands.clone(), commands);
        obj.insert_new(k.state.clone(), state);
        Ok(Value::Object(self.heap.alloc_object(obj)?))
    }

    pub(super) fn native_create_element(
        &mut self,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let tag = args.first().ok_or_else(|| {
            ScriptError::invalid_control("createElement requires a component type")
        })?;
        let props_arg = args.get(1).cloned().unwrap_or(Value::Null);
        self.create_element_inner(tag, props_arg, args.get(2..).unwrap_or(&[]), span, host)
    }

    fn create_element_inner(
        &mut self,
        tag: &Value,
        props_arg: Value,
        raw_children: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let mut children = Vec::with_capacity(raw_children.len());
        let mut visited = 0usize;
        self.flatten_children(raw_children, &mut children, 0, &mut visited, host)?;

        if let Value::Closure(cid) = tag {
            let mut props_obj = match props_arg {
                Value::Object(pid) => self.heap.obj(pid).clone(),
                _ => JsObject::new(),
            };
            if !children.is_empty() {
                let arr = self.heap.alloc_array(children)?;
                props_obj.set("children".into(), Value::Array(arr), span)?;
            }
            let merged_id = self.heap.alloc_object(props_obj)?;
            return self.call_closure(
                *cid,
                Value::Undefined,
                &[Value::Object(merged_id)],
                span,
                host,
            );
        }

        let kind = match tag {
            Value::Native(NativeFn::UiComponent(k)) => *k,
            Value::String(name) => UiKind::from_tag(name).ok_or_else(|| {
                ScriptError::invalid_control(format!("unsupported UI element `{name}`"))
            })?,
            _ => {
                return Err(ScriptError::invalid_control(
                    "unsupported createElement component",
                ));
            }
        };
        let props = match props_arg {
            Value::Null | Value::Undefined => self.heap.alloc_object(JsObject::new())?,
            Value::Object(oid) => oid,
            _ => {
                return Err(ScriptError::invalid_control(
                    "element props must be an object or null",
                ));
            }
        };
        if children.is_empty()
            && let Some(prop_children) = self.heap.obj(props).get("children").cloned()
        {
            self.flatten_children(&[prop_children], &mut children, 0, &mut visited, host)?;
        }
        Ok(Value::Element(self.heap.alloc_element(JsElement {
            kind,
            props,
            children,
        })?))
    }

    pub(super) fn native_ui_component(
        &mut self,
        kind: UiKind,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let props = args.first().cloned().unwrap_or(Value::Null);
        self.create_element_inner(
            &Value::Native(NativeFn::UiComponent(kind)),
            props,
            args.get(1..).unwrap_or(&[]),
            span,
            host,
        )
    }

    pub(super) fn native_ui_text_helper(
        &mut self,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let props = match args.first() {
            Some(Value::Object(oid)) => *oid,
            other => {
                let s = match other {
                    Some(Value::String(js)) => js.clone(),
                    Some(v) => {
                        let text = self.value_to_string(v, host)?;
                        self.heap.alloc_string(text)?
                    }
                    None => self.heap.alloc_str("")?,
                };
                let mut obj = JsObject::with_capacity(1);
                obj.set("text".into(), Value::String(s), span)?;
                self.heap.alloc_object(obj)?
            }
        };
        Ok(Value::Element(self.heap.alloc_element(JsElement {
            kind: UiKind::Text,
            props,
            children: Vec::new(),
        })?))
    }

    pub(super) fn native_ui_list_helper(
        &mut self,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let aid = match args.first() {
            Some(Value::Array(aid)) => *aid,
            Some(Value::Object(props)) => {
                return Ok(Value::Element(self.heap.alloc_element(JsElement {
                    kind: UiKind::List,
                    props: *props,
                    children: Vec::new(),
                })?));
            }
            _ => {
                return Err(ScriptError::invalid_output(
                    "ui.list expects an array of items",
                ));
            }
        };
        let mapper = args.get(1).cloned();
        if mapper.as_ref().is_some_and(|f| !f.is_callable()) {
            return Err(ScriptError::invalid_output(
                "ui.list mapper must be a function",
            ));
        }
        let len = self.heap.arr(aid).len();
        let mut children = Vec::with_capacity(len);
        for idx in 0..len {
            self.step(host)?;
            let item = self
                .heap
                .arr(aid)
                .get(idx)
                .cloned()
                .unwrap_or(Value::Undefined);
            let rendered = match &mapper {
                Some(f) => self.call_value(
                    f.clone(),
                    Value::Undefined,
                    &[item, Value::Number(idx as f64)],
                    span,
                    host,
                )?,
                None => item,
            };
            children.push(rendered);
        }
        let props = self.heap.alloc_object(JsObject::new())?;
        Ok(Value::Element(self.heap.alloc_element(JsElement {
            kind: UiKind::List,
            props,
            children,
        })?))
    }

    #[inline]
    fn charge_ui_node(
        &mut self,
        visited: &mut usize,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        self.step(host)?;
        *visited = visited.saturating_add(1);
        if *visited > self.limits.max_collection_len.saturating_mul(4).max(256) {
            return Err(ScriptError::CollectionLimitExceeded {
                limit: self.limits.max_collection_len,
            });
        }
        Ok(())
    }

    fn flatten_children(
        &mut self,
        items: &[Value],
        out: &mut Vec<Value>,
        depth: usize,
        visited: &mut usize,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        self.charge_ui_node(visited, host)?;
        if depth > MAX_UI_DEPTH {
            return Err(ScriptError::invalid_control(
                "UI element tree exceeds maximum nesting depth",
            ));
        }
        for item in items {
            self.charge_ui_node(visited, host)?;
            match item {
                Value::Undefined | Value::Null | Value::Bool(_) => {}
                Value::Array(aid) => {
                    let nested = self.heap.arr(*aid).to_vec();
                    self.flatten_children(&nested, out, depth + 1, visited, host)?;
                }
                other => {
                    self.check_collection_len(out.len().saturating_add(1))?;
                    out.push(other.clone());
                }
            }
        }
        Ok(())
    }

    pub(super) fn extract_panel_output(
        &mut self,
        value: &Value,
        host: &mut dyn HostBridge,
    ) -> Result<PanelOutput, ScriptError> {
        let mut output = PanelOutput::default();
        let mut walk = UiWalk::new(self.limits.max_heap_bytes);
        match value {
            Value::Element(_) | Value::Array(_) => {
                self.collect_panel_value(value, &mut output, &mut walk, 0, host)?;
            }
            Value::Object(oid) => {
                if let Some(t) = str_prop(self.heap.obj(*oid), "title") {
                    output.title = Some(walk.alloc_str(t)?);
                }
                if let Some(Value::Array(layout_id)) = self.heap.obj(*oid).get("layout").cloned() {
                    let len = self.heap.arr(layout_id).len();
                    for i in 0..len {
                        self.charge_ui_node(&mut walk.visited, host)?;
                        self.check_collection_len(output.layout.len().saturating_add(1))?;
                        let Value::String(ref slot) = self.heap.arr(layout_id)[i] else {
                            return Err(ScriptError::invalid_control(
                                "panel layout entries must be strings",
                            ));
                        };
                        walk.charge_bytes(LAYOUT_ENTRY_BYTES)?;
                        output.layout.push(walk.alloc_str(slot)?);
                    }
                }
                let mut found = false;
                for key in ["button", "controls", "children"] {
                    if let Some(val) = self.heap.obj(*oid).get(key).cloned() {
                        found = true;
                        self.collect_panel_value(&val, &mut output, &mut walk, 0, host)?;
                    }
                }
                if !found && self.heap.obj(*oid).contains_key("id") {
                    self.push_control(&mut output.controls, *oid, None, &mut walk)?;
                }
            }
            _ => {
                return Err(ScriptError::invalid_output(
                    "panel() must return a UI element, control array, or panel descriptor object",
                ));
            }
        }
        Ok(output)
    }

    fn push_control(
        &mut self,
        controls: &mut Vec<ControlDescriptor>,
        oid: ObjId,
        hint: Option<(UiKind, String)>,
        walk: &mut UiWalk,
    ) -> Result<(), ScriptError> {
        self.check_collection_len(controls.len().saturating_add(1))?;
        let desc = self.extract_descriptor_from_object(oid, hint, walk)?;
        controls.push(desc);
        Ok(())
    }

    fn collect_panel_value(
        &mut self,
        value: &Value,
        output: &mut PanelOutput,
        walk: &mut UiWalk,
        depth: usize,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        self.charge_ui_node(&mut walk.visited, host)?;
        if depth > MAX_UI_DEPTH {
            return Err(ScriptError::invalid_control(
                "UI element tree exceeds maximum nesting depth",
            ));
        }
        match value {
            Value::Undefined | Value::Null | Value::Bool(_) => Ok(()),
            Value::Array(aid) => {
                for i in 0..self.heap.arr(*aid).len() {
                    let item = self.heap.arr(*aid)[i].clone();
                    self.collect_panel_value(&item, output, walk, depth + 1, host)?;
                }
                Ok(())
            }
            Value::Object(oid) => self.push_control(&mut output.controls, *oid, None, walk),
            Value::Element(eid) => {
                self.charge_ui_node(&mut walk.visited, host)?;
                let (kind, props, child_len) = {
                    let e = self.heap.element(*eid);
                    (e.kind, e.props, e.children.len())
                };
                if matches!(kind, UiKind::Button | UiKind::Toggle | UiKind::Text) {
                    let text = self.collect_inline_text(*eid, child_len, walk, host)?;
                    return self.push_control(
                        &mut output.controls,
                        props,
                        Some((kind, text)),
                        walk,
                    );
                }
                if kind == UiKind::Section
                    && output.title.is_none()
                    && let Some(t) = str_prop(self.heap.obj(props), "title")
                {
                    output.title = Some(walk.alloc_str(t)?);
                }
                for i in 0..child_len {
                    let child = self.heap.element(*eid).children[i].clone();
                    self.collect_panel_value(&child, output, walk, depth + 1, host)?;
                }
                Ok(())
            }
            _ => Err(ScriptError::invalid_control(
                "unexpected non-control value in panel output",
            )),
        }
    }

    fn collect_inline_text(
        &mut self,
        eid: ElemId,
        child_len: usize,
        walk: &UiWalk,
        host: &mut dyn HostBridge,
    ) -> Result<String, ScriptError> {
        let mut buf = String::new();
        for i in 0..child_len {
            self.step(host)?;
            match &self.heap.element(eid).children[i] {
                Value::String(s) => {
                    let s = s.clone();
                    walk.check_additional(buf.len().saturating_add(s.len()))?;
                    self.push_bounded(&mut buf, &s)?;
                }
                Value::Number(n) => {
                    let formatted = format_js_number(*n);
                    walk.check_additional(buf.len().saturating_add(formatted.len()))?;
                    self.push_bounded(&mut buf, &formatted)?;
                }
                _ => {}
            }
        }
        Ok(buf)
    }

    fn extract_descriptor_from_object(
        &mut self,
        oid: ObjId,
        hint: Option<(UiKind, String)>,
        walk: &mut UiWalk,
    ) -> Result<ControlDescriptor, ScriptError> {
        walk.charge_bytes(CONTROL_ENTRY_BYTES)?;
        let obj = self.heap.obj(oid);
        let role_str = str_prop(obj, "role")
            .or_else(|| hint.as_ref().map(|(k, _)| k.role()))
            .unwrap_or("button");
        let role = walk.alloc_str(role_str)?;
        let is_text = role == "text";
        let id = match obj.get("id") {
            Some(Value::String(s)) if !s.trim().is_empty() => walk.alloc_str(s)?,
            None if is_text => {
                let idx = walk.text_auto_idx;
                walk.text_auto_idx += 1;
                let auto_id = format!("text-{idx}");
                walk.charge_bytes(auto_id.len())?;
                auto_id
            }
            _ => {
                return Err(ScriptError::invalid_control(format!(
                    "{role} control requires a non-empty string `id`"
                )));
            }
        };
        let child_text = hint.as_ref().map_or("", |(_, t)| t.as_str());
        let fallback_text =
            str_prop(obj, "text").or((!child_text.is_empty()).then_some(child_text));
        let label = match obj.get("label") {
            Some(Value::String(s)) => walk.alloc_str(s)?,
            Some(_) => {
                return Err(ScriptError::invalid_control(format!(
                    "control `{id}` label must be a string"
                )));
            }
            None => walk.alloc_str(fallback_text.unwrap_or_default())?,
        };
        if !is_text && label.trim().is_empty() {
            return Err(ScriptError::invalid_control(format!(
                "control `{id}` missing accessible label"
            )));
        }
        let value = match obj.get("value") {
            Some(Value::String(s)) => Some(walk.alloc_str(s)?),
            Some(Value::Number(n)) => {
                let formatted = format_js_number(*n);
                walk.charge_bytes(formatted.len())?;
                Some(formatted)
            }
            Some(Value::Bool(b)) => Some(walk.alloc_str(if *b { "true" } else { "false" })?),
            Some(Value::Undefined | Value::Null) | None => is_text
                .then_some(fallback_text)
                .flatten()
                .map(|s| walk.alloc_str(s))
                .transpose()?,
            _ => {
                return Err(ScriptError::invalid_control(format!(
                    "control `{id}` value must be a primitive"
                )));
            }
        };
        let description = match obj.get("description") {
            Some(Value::String(s)) => Some(walk.alloc_str(s)?),
            Some(Value::Undefined | Value::Null) | None => None,
            _ => {
                return Err(ScriptError::invalid_control(format!(
                    "control `{id}` description must be a string"
                )));
            }
        };
        let disabled = match obj.get("disabled") {
            Some(Value::Bool(b)) => *b,
            Some(Value::Undefined | Value::Null) | None => false,
            _ => {
                return Err(ScriptError::invalid_control(format!(
                    "control `{id}` disabled must be a boolean"
                )));
            }
        };
        let cmd_prop = obj.get("command").filter(|v| !v.is_nullish());
        let cb_prop = ["onClick", "onPress", "onAction", "onChange"]
            .into_iter()
            .find_map(|k| obj.get(k))
            .filter(|v| !v.is_nullish());
        let action = match (cb_prop, cmd_prop) {
            (Some(_), Some(_)) => {
                return Err(ScriptError::invalid_control(format!(
                    "control `{id}` cannot specify both `command` and callback handler"
                )));
            }
            (Some(&Value::Closure(cid)), None) => {
                ControlAction::Callback(self.register_callback(cid)?)
            }
            (Some(_), None) => {
                return Err(ScriptError::invalid_control(format!(
                    "control `{id}` event handler must be a function"
                )));
            }
            (None, Some(Value::String(cmd))) if !cmd.trim().is_empty() => {
                ControlAction::Command(walk.alloc_str(cmd)?)
            }
            (None, Some(Value::String(_))) => {
                return Err(ScriptError::invalid_control(format!(
                    "control `{id}` command cannot be empty"
                )));
            }
            (None, Some(_)) => {
                return Err(ScriptError::invalid_control(format!(
                    "control `{id}` command must be a string"
                )));
            }
            (None, None) => ControlAction::None,
        };
        Ok(ControlDescriptor {
            id,
            label,
            role,
            action,
            value,
            description,
            disabled,
        })
    }

    fn register_callback(&mut self, closure: ClosureId) -> Result<CallbackId, ScriptError> {
        if self.callbacks.len() >= self.limits.max_callbacks {
            return Err(ScriptError::CallbackLimitExceeded {
                limit: self.limits.max_callbacks,
            });
        }
        let id = CallbackId(self.next_callback_id);
        self.next_callback_id = self.next_callback_id.saturating_add(1);
        self.callbacks.insert(id, closure);
        Ok(id)
    }

    pub(super) fn extract_viewer_output(
        &mut self,
        value: &Value,
        host: &mut dyn HostBridge,
    ) -> Result<ViewerOutput, ScriptError> {
        let mut output = ViewerOutput::default();
        let mut walk = UiWalk::new(self.limits.max_heap_bytes);
        self.collect_viewer_value(value, &mut output, &mut walk, 0, host)?;
        Ok(output)
    }

    fn push_viewer_block(
        &self,
        output: &mut ViewerOutput,
        walk: &mut UiWalk,
        kind: &str,
        text: &str,
    ) -> Result<(), ScriptError> {
        self.check_collection_len(output.blocks.len().saturating_add(1))?;
        walk.charge_bytes(VIEWER_BLOCK_ENTRY_BYTES)?;
        let kind = walk.alloc_str(kind)?;
        let text = walk.alloc_str(text)?;
        output.blocks.push(ViewerBlock { kind, text });
        Ok(())
    }

    fn push_viewer_block_charged(
        &self,
        output: &mut ViewerOutput,
        walk: &mut UiWalk,
        kind: &str,
        text: String,
    ) -> Result<(), ScriptError> {
        self.check_collection_len(output.blocks.len().saturating_add(1))?;
        walk.charge_bytes(VIEWER_BLOCK_ENTRY_BYTES)?;
        let kind = walk.alloc_str(kind)?;
        output.blocks.push(ViewerBlock { kind, text });
        Ok(())
    }

    fn collect_viewer_value(
        &mut self,
        value: &Value,
        output: &mut ViewerOutput,
        walk: &mut UiWalk,
        depth: usize,
        host: &mut dyn HostBridge,
    ) -> Result<(), ScriptError> {
        self.charge_ui_node(&mut walk.visited, host)?;
        if depth > MAX_UI_DEPTH {
            return Err(ScriptError::invalid_output(
                "viewer output nesting depth exceeded",
            ));
        }
        match value {
            Value::Undefined | Value::Null => Ok(()),
            Value::String(s) => self.push_viewer_block(output, walk, "text", s),
            Value::Array(aid) => {
                for i in 0..self.heap.arr(*aid).len() {
                    let item = self.heap.arr(*aid)[i].clone();
                    self.collect_viewer_value(&item, output, walk, depth + 1, host)?;
                }
                Ok(())
            }
            Value::Element(eid) => {
                let (kind, props, child_len) = {
                    let e = self.heap.element(*eid);
                    (e.kind, e.props, e.children.len())
                };
                match kind {
                    UiKind::Text => {
                        let prop_text = str_prop(self.heap.obj(props), "text")
                            .or_else(|| str_prop(self.heap.obj(props), "label"));
                        if let Some(t) = prop_text {
                            self.push_viewer_block(output, walk, "text", t)
                        } else {
                            let text = self.collect_inline_text(*eid, child_len, walk, host)?;
                            walk.charge_bytes(text.len())?;
                            self.push_viewer_block_charged(output, walk, "text", text)
                        }
                    }
                    UiKind::Button | UiKind::Toggle => {
                        let text = self.collect_inline_text(*eid, child_len, walk, host)?;
                        self.push_control(&mut output.controls, props, Some((kind, text)), walk)
                    }
                    _ => {
                        if kind == UiKind::Section
                            && output.title.is_none()
                            && let Some(t) = str_prop(self.heap.obj(props), "title")
                        {
                            output.title = Some(walk.alloc_str(t)?);
                        }
                        for i in 0..child_len {
                            let child = self.heap.element(*eid).children[i].clone();
                            self.collect_viewer_value(&child, output, walk, depth + 1, host)?;
                        }
                        Ok(())
                    }
                }
            }
            Value::Object(oid) => {
                let title = str_prop(self.heap.obj(*oid), "title")
                    .map(|t| walk.alloc_str(t))
                    .transpose()?;
                let body = str_prop(self.heap.obj(*oid), "body")
                    .map(|b| walk.alloc_str(b))
                    .transpose()?;
                let (blocks, controls) = {
                    let obj = self.heap.obj(*oid);
                    (obj.get("blocks").cloned(), obj.get("controls").cloned())
                };
                if let Some(t) = title {
                    output.title = Some(t);
                }
                if let Some(b) = body {
                    self.push_viewer_block_charged(output, walk, "text", b)?;
                }
                match blocks {
                    Some(Value::Array(aid)) => {
                        for i in 0..self.heap.arr(aid).len() {
                            self.charge_ui_node(&mut walk.visited, host)?;
                            let item = self.heap.arr(aid)[i].clone();
                            if let Value::Object(boid) = item {
                                let bobj = self.heap.obj(boid);
                                let kind = str_prop(bobj, "kind").unwrap_or("text");
                                let text = str_prop(bobj, "text").ok_or_else(|| {
                                    ScriptError::invalid_output(
                                        "viewer block object requires string `text`",
                                    )
                                })?;
                                self.push_viewer_block(output, walk, kind, text)?;
                            } else {
                                self.collect_viewer_value(&item, output, walk, depth + 1, host)?;
                            }
                        }
                    }
                    Some(other) => {
                        self.collect_viewer_value(&other, output, walk, depth + 1, host)?
                    }
                    None => {}
                }
                if let Some(controls) = controls {
                    let mut tmp = PanelOutput::default();
                    self.collect_panel_value(&controls, &mut tmp, walk, depth + 1, host)?;
                    self.check_collection_len(
                        output.controls.len().saturating_add(tmp.controls.len()),
                    )?;
                    output.controls.extend(tmp.controls);
                }
                Ok(())
            }
            _ => Err(ScriptError::invalid_output(
                "open() must return a UI element, text, array, or viewer object",
            )),
        }
    }
}
