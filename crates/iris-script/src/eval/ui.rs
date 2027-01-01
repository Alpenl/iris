//! Host context construction, JSX `createElement` runtime, and semantic control/viewer extraction.
use super::Vm;
use crate::{
    error::{CallbackId, ScriptError, SourceSpan},
    types::{ControlAction, ControlDescriptor, HostBridge, PanelOutput, ViewerBlock, ViewerOutput},
    value::{ElemId, JsElement, JsObject, NativeFn, ObjId, UiKind, Value},
};

use std::sync::{Arc, OnceLock};

const MAX_UI_DEPTH: usize = 32;

struct UiKeys {
    members: [(Arc<str>, NativeFn); 15],
    commands: Arc<str>,
    state: Arc<str>,
    run: Arc<str>,
    get: Arc<str>,
    set: Arc<str>,
    update: Arc<str>,
    media: Arc<str>,
    ui: Arc<str>,
    resource: Arc<str>,
    read_text: Arc<str>,
}

fn ui_keys() -> &'static UiKeys {
    static KEYS: OnceLock<UiKeys> = OnceLock::new();
    KEYS.get_or_init(|| UiKeys {
        members: [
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
        ]
        .map(|(k, v)| (Arc::from(k), v)),
        commands: Arc::from("commands"),
        state: Arc::from("state"),
        run: Arc::from("run"),
        get: Arc::from("get"),
        set: Arc::from("set"),
        update: Arc::from("update"),
        media: Arc::from("media"),
        ui: Arc::from("ui"),
        resource: Arc::from("resource"),
        read_text: Arc::from("readText"),
    })
}

impl Vm {
    fn alloc_obj_pairs(&mut self, pairs: &[(&Arc<str>, Value)]) -> Result<ObjId, ScriptError> {
        let mut obj = JsObject::with_capacity(pairs.len());
        for (k, v) in pairs {
            obj.set_arc((*k).clone(), v.clone(), None)?;
        }
        self.heap.alloc_object(obj)
    }

    pub(super) fn build_ui_object(
        &mut self,
        include_host_handles: bool,
    ) -> Result<ObjId, ScriptError> {
        let k = ui_keys();
        let mut ui = JsObject::with_capacity(if include_host_handles { 17 } else { 15 });
        for (name, func) in &k.members {
            ui.set_arc(name.clone(), Value::Native(*func), None)?;
        }
        if include_host_handles {
            let commands = self.build_commands_object()?;
            let state = self.build_state_object()?;
            ui.set_arc(k.commands.clone(), Value::Object(commands), None)?;
            ui.set_arc(k.state.clone(), Value::Object(state), None)?;
        }
        self.heap.alloc_object(ui)
    }

    fn build_commands_object(&mut self) -> Result<ObjId, ScriptError> {
        self.alloc_obj_pairs(&[(&ui_keys().run, Value::Native(NativeFn::CommandsRun))])
    }

    fn build_state_object(&mut self) -> Result<ObjId, ScriptError> {
        let k = ui_keys();
        let media = self.alloc_obj_pairs(&[
            (&k.get, Value::Native(NativeFn::MediaGet)),
            (&k.set, Value::Native(NativeFn::MediaSet)),
            (&k.update, Value::Native(NativeFn::MediaUpdate)),
        ])?;
        self.alloc_obj_pairs(&[(&k.media, Value::Object(media))])
    }

    pub(super) fn build_host_context(&mut self, with_resource: bool) -> Result<Value, ScriptError> {
        let k = ui_keys();
        let commands = Value::Object(self.build_commands_object()?);
        let state = Value::Object(self.build_state_object()?);
        let ui = Value::Object(self.build_ui_object(false)?);
        let mut pairs = Vec::with_capacity(4);
        if with_resource {
            let resource =
                self.alloc_obj_pairs(&[(&k.read_text, Value::Native(NativeFn::ResourceReadText))])?;
            pairs.push((&k.resource, Value::Object(resource)));
        }
        pairs.extend([(&k.ui, ui), (&k.commands, commands), (&k.state, state)]);
        Ok(Value::Object(self.alloc_obj_pairs(&pairs)?))
    }

    pub(super) fn native_create_element(
        &mut self,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let Some(tag) = args.first() else {
            return Err(ScriptError::invalid_control(
                "createElement requires a component type",
            ));
        };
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
        let mut flat_children = Vec::new();
        let mut visited = 0usize;
        self.flatten_children(raw_children, &mut flat_children, 0, &mut visited, host)?;

        if let Value::Closure(cid) = tag {
            let mut props_obj = JsObject::new();
            if let Value::Object(pid) = props_arg {
                for (k, v) in self.heap.obj(pid).iter_arc() {
                    props_obj.set_arc(k.clone(), v.clone(), span)?;
                }
            }
            if !flat_children.is_empty() {
                let arr = self.heap.alloc_array(flat_children)?;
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

        let props_id = match props_arg {
            Value::Null | Value::Undefined => self.heap.alloc_object(JsObject::new())?,
            Value::Object(oid) => oid,
            _ => {
                return Err(ScriptError::invalid_control(
                    "element props must be an object or null",
                ));
            }
        };

        if let Some(prop_children) = self.heap.obj(props_id).get("children").cloned()
            && flat_children.is_empty()
        {
            self.flatten_children(&[prop_children], &mut flat_children, 0, &mut visited, host)?;
        }

        Ok(Value::Element(self.heap.alloc_element(JsElement {
            kind,
            props: props_id,
            children: flat_children,
        })?))
    }

    pub(super) fn native_ui_component(
        &mut self,
        kind: UiKind,
        args: &[Value],
        span: Option<SourceSpan>,
        host: &mut dyn HostBridge,
    ) -> Result<Value, ScriptError> {
        let props_arg = args.first().cloned().unwrap_or(Value::Null);
        let raw_children = args.get(1..).unwrap_or(&[]);
        self.create_element_inner(
            &Value::Native(NativeFn::UiComponent(kind)),
            props_arg,
            raw_children,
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
                let text = match other {
                    Some(v) => self.value_to_string(v, host)?,
                    None => String::new(),
                };
                let s = self.heap.alloc_string(text)?;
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
        let items = match args.first() {
            Some(Value::Array(aid)) => self.heap.arr(*aid).to_vec(),
            Some(Value::Object(oid)) => {
                let elem = JsElement {
                    kind: UiKind::List,
                    props: *oid,
                    children: Vec::new(),
                };
                return Ok(Value::Element(self.heap.alloc_element(elem)?));
            }
            _ => {
                return Err(ScriptError::InvalidOutput {
                    reason: "ui.list expects an array of items".into(),
                });
            }
        };
        let mapper = args.get(1).cloned();
        let mut children = Vec::with_capacity(items.len());
        for (idx, item) in items.into_iter().enumerate() {
            self.step(host)?;
            let rendered = if let Some(ref func) = mapper {
                if !func.is_callable() {
                    return Err(ScriptError::InvalidOutput {
                        reason: "ui.list mapper must be a function".into(),
                    });
                }
                self.call_value(
                    func.clone(),
                    Value::Undefined,
                    &[item, Value::Number(idx as f64)],
                    span,
                    host,
                )?
            } else {
                item
            };
            children.push(rendered);
        }
        let props_id = self.heap.alloc_object(JsObject::new())?;
        let elem = JsElement {
            kind: UiKind::List,
            props: props_id,
            children,
        };
        Ok(Value::Element(self.heap.alloc_element(elem)?))
    }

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
        let mut walk = UiWalk::default();
        match value {
            Value::Element(eid) => {
                self.collect_panel_element(*eid, &mut output, &mut walk, 0, host)?
            }
            Value::Array(aid) => {
                for item in self.heap.arr(*aid).to_vec() {
                    self.collect_panel_value(&item, &mut output, &mut walk, 0, host)?;
                }
            }
            Value::Object(oid) => {
                if let Some(Value::String(t)) = self.heap.obj(*oid).get("title") {
                    output.title = Some(t.to_string());
                }
                if let Some(Value::Array(layout_id)) = self.heap.obj(*oid).get("layout").cloned() {
                    for item in self.heap.arr(layout_id).to_vec() {
                        self.charge_ui_node(&mut walk.visited, host)?;
                        self.check_collection_len(output.layout.len().saturating_add(1))?;
                        let Value::String(slot) = item else {
                            return Err(ScriptError::invalid_control(
                                "panel layout entries must be strings",
                            ));
                        };
                        output.layout.push(slot.to_string());
                    }
                }
                let mut found_any = false;
                for key in ["button", "controls", "children"] {
                    if let Some(val) = self.heap.obj(*oid).get(key).cloned() {
                        found_any = true;
                        self.collect_panel_value(&val, &mut output, &mut walk, 0, host)?;
                    }
                }
                if !found_any && self.heap.obj(*oid).contains_key("id") {
                    self.push_control(&mut output.controls, *oid, None, &mut walk.text_auto_idx)?;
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
        element_hint: Option<(UiKind, String)>,
        text_auto_idx: &mut usize,
    ) -> Result<(), ScriptError> {
        self.check_collection_len(controls.len().saturating_add(1))?;
        let desc = self.extract_descriptor_from_object(oid, element_hint, text_auto_idx)?;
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
            Value::Element(eid) => self.collect_panel_element(*eid, output, walk, depth, host),
            Value::Array(aid) => {
                for item in self.heap.arr(*aid).to_vec() {
                    self.collect_panel_value(&item, output, walk, depth + 1, host)?;
                }
                Ok(())
            }
            Value::Object(oid) => {
                self.push_control(&mut output.controls, *oid, None, &mut walk.text_auto_idx)
            }
            _ => Err(ScriptError::invalid_control(
                "unexpected non-control value in panel output",
            )),
        }
    }

    fn collect_panel_element(
        &mut self,
        eid: ElemId,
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
        let elem = self.heap.element(eid).clone();
        match elem.kind {
            UiKind::Button | UiKind::Toggle | UiKind::Text => {
                let child_text = self.collect_inline_text(&elem.children, host)?;
                self.push_control(
                    &mut output.controls,
                    elem.props,
                    Some((elem.kind, child_text)),
                    &mut walk.text_auto_idx,
                )
            }
            kind => {
                if kind == UiKind::Section
                    && output.title.is_none()
                    && let Some(title) = str_prop(self.heap.obj(elem.props), "title")
                {
                    output.title = Some(title.to_owned());
                }
                for child in &elem.children {
                    self.collect_panel_value(child, output, walk, depth + 1, host)?;
                }
                Ok(())
            }
        }
    }

    fn collect_inline_text(
        &mut self,
        children: &[Value],
        host: &mut dyn HostBridge,
    ) -> Result<String, ScriptError> {
        let mut buf = String::new();
        for child in children {
            self.step(host)?;
            match child {
                Value::String(s) => self.push_bounded(&mut buf, s)?,
                Value::Number(_) => {
                    let s = self.value_to_string(child, host)?;
                    self.push_bounded(&mut buf, &s)?;
                }
                _ => {}
            }
        }
        Ok(buf)
    }

    fn extract_descriptor_from_object(
        &mut self,
        oid: ObjId,
        element_hint: Option<(UiKind, String)>,
        text_auto_idx: &mut usize,
    ) -> Result<ControlDescriptor, ScriptError> {
        let obj = self.heap.obj(oid);
        let role = str_prop(obj, "role")
            .map(str::to_owned)
            .or_else(|| element_hint.as_ref().map(|(k, _)| k.role().to_owned()))
            .unwrap_or_else(|| "button".to_owned());
        let is_text = role == "text";

        let id = match obj.get("id") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.to_string(),
            None if is_text => {
                let idx = *text_auto_idx;
                *text_auto_idx += 1;
                format!("text-{idx}")
            }
            _ => {
                return Err(ScriptError::invalid_control(format!(
                    "{role} control requires a non-empty string `id`"
                )));
            }
        };

        let child_text = element_hint.as_ref().map_or("", |(_, t)| t.as_str());
        let fallback_text =
            str_prop(obj, "text").or((!child_text.is_empty()).then_some(child_text));
        let label = match obj.get("label") {
            Some(Value::String(s)) => s.to_string(),
            Some(_) => {
                return Err(ScriptError::invalid_control(format!(
                    "control `{id}` label must be a string"
                )));
            }
            None => fallback_text.unwrap_or_default().to_owned(),
        };
        if !is_text && label.trim().is_empty() {
            return Err(ScriptError::invalid_control(format!(
                "control `{id}` missing accessible label"
            )));
        }

        let value = match obj.get("value") {
            Some(Value::String(s)) => Some(s.to_string()),
            Some(Value::Number(n)) => Some(crate::value::format_js_number(*n)),
            Some(Value::Bool(b)) => Some(b.to_string()),
            Some(Value::Undefined | Value::Null) | None => is_text
                .then_some(fallback_text)
                .flatten()
                .map(str::to_owned),
            _ => {
                return Err(ScriptError::invalid_control(format!(
                    "control `{id}` value must be a primitive"
                )));
            }
        };

        let description = match obj.get("description") {
            Some(Value::String(s)) => Some(s.to_string()),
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
            (Some(Value::Closure(cid)), None) => {
                ControlAction::Callback(self.register_callback(*cid)?)
            }
            (Some(_), None) => {
                return Err(ScriptError::invalid_control(format!(
                    "control `{id}` event handler must be a function"
                )));
            }
            (None, Some(Value::String(cmd_id))) if !cmd_id.trim().is_empty() => {
                ControlAction::Command(cmd_id.to_string())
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

    fn register_callback(
        &mut self,
        closure: crate::value::ClosureId,
    ) -> Result<CallbackId, ScriptError> {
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
        let mut walk = UiWalk::default();
        self.collect_viewer_value(value, &mut output, &mut walk, 0, host)?;
        Ok(output)
    }

    fn push_viewer_block(
        &self,
        output: &mut ViewerOutput,
        kind: String,
        text: String,
    ) -> Result<(), ScriptError> {
        self.check_collection_len(output.blocks.len().saturating_add(1))?;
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
            Value::String(s) => self.push_viewer_block(output, "text".into(), s.to_string()),
            Value::Element(eid) => {
                let elem = self.heap.element(*eid).clone();
                match elem.kind {
                    UiKind::Text => {
                        let text = str_prop(self.heap.obj(elem.props), "text")
                            .or_else(|| str_prop(self.heap.obj(elem.props), "label"))
                            .map(str::to_owned)
                            .map_or_else(|| self.collect_inline_text(&elem.children, host), Ok)?;
                        self.push_viewer_block(output, "text".into(), text)
                    }
                    UiKind::Button | UiKind::Toggle => {
                        let child_text = self.collect_inline_text(&elem.children, host)?;
                        self.push_control(
                            &mut output.controls,
                            elem.props,
                            Some((elem.kind, child_text)),
                            &mut walk.text_auto_idx,
                        )
                    }
                    kind => {
                        if kind == UiKind::Section
                            && output.title.is_none()
                            && let Some(title) = str_prop(self.heap.obj(elem.props), "title")
                        {
                            output.title = Some(title.to_owned());
                        }
                        for child in &elem.children {
                            self.collect_viewer_value(child, output, walk, depth + 1, host)?;
                        }
                        Ok(())
                    }
                }
            }
            Value::Array(aid) => {
                for item in self.heap.arr(*aid).to_vec() {
                    self.collect_viewer_value(&item, output, walk, depth + 1, host)?;
                }
                Ok(())
            }
            Value::Object(oid) => {
                let obj = self.heap.obj(*oid);
                let title = str_prop(obj, "title").map(str::to_owned);
                let body = str_prop(obj, "body").map(str::to_owned);
                let blocks = obj.get("blocks").cloned();
                let controls = obj.get("controls").cloned();
                if let Some(title) = title {
                    output.title = Some(title);
                }
                if let Some(body) = body {
                    self.push_viewer_block(output, "text".into(), body)?;
                }
                if let Some(blocks) = blocks {
                    match blocks {
                        Value::Array(aid) => {
                            for item in self.heap.arr(aid).to_vec() {
                                self.charge_ui_node(&mut walk.visited, host)?;
                                if let Value::Object(boid) = item {
                                    let bobj = self.heap.obj(boid);
                                    let kind = str_prop(bobj, "kind").unwrap_or("text").to_owned();
                                    let text = str_prop(bobj, "text")
                                        .ok_or_else(|| {
                                            ScriptError::invalid_output(
                                                "viewer block object requires string `text`",
                                            )
                                        })?
                                        .to_owned();
                                    self.push_viewer_block(output, kind, text)?;
                                } else {
                                    self.collect_viewer_value(
                                        &item,
                                        output,
                                        walk,
                                        depth + 1,
                                        host,
                                    )?;
                                }
                            }
                        }
                        other => {
                            self.collect_viewer_value(&other, output, walk, depth + 1, host)?
                        }
                    }
                }
                if let Some(controls) = controls {
                    let mut panel_tmp = PanelOutput::default();
                    self.collect_panel_value(&controls, &mut panel_tmp, walk, depth + 1, host)?;
                    self.check_collection_len(
                        output
                            .controls
                            .len()
                            .saturating_add(panel_tmp.controls.len()),
                    )?;
                    output.controls.extend(panel_tmp.controls);
                }
                Ok(())
            }
            _ => Err(ScriptError::invalid_output(
                "open() must return a UI element, text, array, or viewer object",
            )),
        }
    }
}

#[derive(Default)]
struct UiWalk {
    text_auto_idx: usize,
    visited: usize,
}

fn str_prop<'a>(obj: &'a JsObject, key: &str) -> Option<&'a str> {
    match obj.get(key) {
        Some(Value::String(s)) => Some(s.as_ref()),
        _ => None,
    }
}
