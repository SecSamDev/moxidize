use std::{collections::BTreeMap, fmt, time::Duration};

use serde::{
    de::{self, Visitor},
    ser::{SerializeMap, SerializeSeq},
    Deserialize, Deserializer, Serialize,
};

use crate::{
    common::{deserialize_null_default, string_to_duration},
    variables::TestVariables,
};

pub const REMOTE_SERVER: &str = "remote_server";

#[derive(Clone, Debug, Default, Serialize, Deserialize, Hash)]
pub struct ScenarioParameters {
    #[serde(flatten)]
    pub global: TestParameters,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub windows: TestParameters,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub linux: TestParameters,
}

impl ScenarioParameters {
    pub fn merge_with(&self, overrides: &ScenarioParameters) -> ScenarioParameters {
        let mut merged = self.clone();
        for (k, v) in &overrides.global.0 {
            merged.global.insert(k, v.clone());
        }
        for (k, v) in &overrides.windows.0 {
            merged.windows.insert(k, v.clone());
        }
        for (k, v) in &overrides.linux.0 {
            merged.linux.insert(k, v.clone());
        }
        merged
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Hash)]
#[serde(transparent)]
pub struct TestParameters(pub BTreeMap<String, TestParameter>);

impl TestParameters {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn inner(&self) -> &BTreeMap<String, TestParameter> {
        &self.0
    }
    pub fn get(&self, name: &str) -> Option<&TestParameter> {
        self.0.get(name)
    }
    pub fn insert(&mut self, name: &str, value: TestParameter) {
        self.0.insert(name.into(), value);
    }
    pub fn contains_key(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }
    pub fn replace_with_vars(&mut self, vars: &TestVariables) {
        for (_, v) in self.0.iter_mut() {
            v.replace_with_vars(vars);
        }
    }

    pub fn replace_with_vars_and_lab(
        &mut self,
        vars: &TestVariables,
        lab_files: &BTreeMap<String, String>,
    ) {
        for (_, v) in self.0.iter_mut() {
            v.replace_with_vars_and_lab(vars, lab_files);
        }
    }
}

impl From<&ScenarioParameters> for TestParameters {
    fn from(value: &ScenarioParameters) -> Self {
        let mut params = Self::new();
        for (k, v) in &value.global.0 {
            params.insert(k, v.clone());
        }
        #[cfg(target_os = "windows")]
        for (k, v) in &value.windows.0 {
            params.insert(k, v.clone());
        }
        #[cfg(target_os = "linux")]
        for (k, v) in &value.linux.0 {
            params.insert(k, v.clone());
        }
        params
    }
}

#[derive(Clone, Debug, Default)]
pub enum TestParameter {
    Text(String),
    Bool(bool),
    U64(u64),
    I64(i64),
    F64(f64),
    Obj(BTreeMap<String, TestParameter>),
    Vec(Vec<TestParameter>),
    #[default]
    Null,
}
struct TestParameterVisitor;

impl<'de> Visitor<'de> for TestParameterVisitor {
    type Value = TestParameter;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a valid parameter type")
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(TestParameter::Text(v.into()))
    }
    fn visit_string<E>(self, v: String) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(TestParameter::Text(v))
    }
    fn visit_i8<E>(self, value: i8) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(TestParameter::I64(value.into()))
    }
    fn visit_i16<E>(self, value: i16) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(TestParameter::I64(value.into()))
    }

    fn visit_i32<E>(self, value: i32) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(TestParameter::I64(value.into()))
    }
    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(TestParameter::I64(value.into()))
    }

    fn visit_u8<E>(self, value: u8) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(TestParameter::U64(value.into()))
    }
    fn visit_u16<E>(self, value: u16) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(TestParameter::U64(value.into()))
    }

    fn visit_u32<E>(self, value: u32) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(TestParameter::U64(value.into()))
    }
    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(TestParameter::U64(value.into()))
    }
    fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(TestParameter::Bool(v))
    }
    fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(TestParameter::Text(v.to_string()))
    }
    fn visit_f32<E>(self, v: f32) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(TestParameter::F64(v.into()))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(TestParameter::F64(v.into()))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(TestParameter::Null)
    }
    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: de::SeqAccess<'de>,
    {
        let mut vc = Vec::with_capacity(seq.size_hint().unwrap_or(32));
        loop {
            let element: TestParameter = match seq.next_element() {
                Ok(Some(v)) => v,
                _ => break,
            };
            vc.push(element);
        }
        Ok(TestParameter::Vec(vc))
    }
    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: de::MapAccess<'de>,
    {
        let mut obj = BTreeMap::new();
        loop {
            let (key, value): (String, TestParameter) = match map.next_entry() {
                Ok(Some(v)) => v,
                _ => break,
            };
            obj.insert(key, value);
        }
        Ok(TestParameter::Obj(obj))
    }
}

impl<'de> Deserialize<'de> for TestParameter {
    fn deserialize<D>(deserializer: D) -> Result<TestParameter, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(TestParameterVisitor)
    }
}

impl TryFrom<&TestParameter> for String {
    type Error = &'static str;
    fn try_from(value: &TestParameter) -> Result<Self, Self::Error> {
        Ok(match value {
            TestParameter::Text(v) => v.into(),
            TestParameter::Bool(v) => v.to_string(),
            TestParameter::U64(v) => v.to_string(),
            TestParameter::I64(v) => v.to_string(),
            TestParameter::F64(v) => v.to_string(),
            TestParameter::Obj(_) => return Err("Cannot convert from obj to string"),
            TestParameter::Vec(_) => return Err("Cannot convert from vec to string"),
            TestParameter::Null => "".into(),
        })
    }
}

impl<'a> TryFrom<&'a TestParameter> for &'a str {
    type Error = &'static str;
    fn try_from(value: &'a TestParameter) -> Result<Self, Self::Error> {
        match value {
            TestParameter::Text(v) => return Ok(v.as_str()),
            TestParameter::Null => return Ok(""),
            _ => Err("Cannot convert to &str"),
        }
    }
}
impl<'a> TryFrom<&'a TestParameter> for &'a BTreeMap<String, TestParameter> {
    type Error = &'static str;
    fn try_from(value: &'a TestParameter) -> Result<Self, Self::Error> {
        match value {
            TestParameter::Obj(v) => Ok(v),
            _ => Err("Cannot convert to Map"),
        }
    }
}

impl TryFrom<&TestParameter> for i32 {
    type Error = &'static str;
    fn try_from(value: &TestParameter) -> Result<Self, Self::Error> {
        Ok(match value {
            TestParameter::U64(v) => *v as i32,
            TestParameter::I64(v) => *v as i32,
            _ => return Err("Invalid numeric value"),
        })
    }
}
impl TryFrom<TestParameter> for i32 {
    type Error = &'static str;
    fn try_from(value: TestParameter) -> Result<Self, Self::Error> {
        Ok(match value {
            TestParameter::U64(v) => v as i32,
            TestParameter::I64(v) => v as i32,
            _ => return Err("Invalid numeric value"),
        })
    }
}

impl TryFrom<&TestParameter> for u64 {
    type Error = &'static str;
    fn try_from(value: &TestParameter) -> Result<Self, Self::Error> {
        Ok(match value {
            TestParameter::U64(v) => *v as u64,
            TestParameter::I64(v) => *v as u64,
            _ => return Err("Invalid numeric value"),
        })
    }
}
impl TryFrom<TestParameter> for u64 {
    type Error = &'static str;
    fn try_from(value: TestParameter) -> Result<Self, Self::Error> {
        Ok(match value {
            TestParameter::U64(v) => v,
            TestParameter::I64(v) => v as u64,
            _ => return Err("Invalid numeric value"),
        })
    }
}

impl TryFrom<&TestParameter> for f32 {
    type Error = &'static str;
    fn try_from(value: &TestParameter) -> Result<Self, Self::Error> {
        Ok(match value {
            TestParameter::F64(v) => *v as f32,
            _ => return Err("Invalid numeric value"),
        })
    }
}
impl TryFrom<TestParameter> for f32 {
    type Error = &'static str;
    fn try_from(value: TestParameter) -> Result<Self, Self::Error> {
        Ok(match value {
            TestParameter::F64(v) => v as f32,
            _ => return Err("Invalid numeric value"),
        })
    }
}

impl TryFrom<&TestParameter> for f64 {
    type Error = &'static str;
    fn try_from(value: &TestParameter) -> Result<Self, Self::Error> {
        Ok(match value {
            TestParameter::F64(v) => *v,
            _ => return Err("Invalid numeric value"),
        })
    }
}
impl TryFrom<TestParameter> for f64 {
    type Error = &'static str;
    fn try_from(value: TestParameter) -> Result<Self, Self::Error> {
        Ok(match value {
            TestParameter::F64(v) => v,
            _ => return Err("Invalid numeric value"),
        })
    }
}

impl TryFrom<&TestParameter> for Duration {
    type Error = &'static str;
    fn try_from(value: &TestParameter) -> Result<Self, Self::Error> {
        Ok(match value {
            TestParameter::U64(v) => Duration::from_secs(*v),
            TestParameter::I64(v) => Duration::from_secs(*v as u64),
            TestParameter::Text(v) => string_to_duration(v).ok_or("Invalid duration string")?,
            _ => return Err("Invalid duration value"),
        })
    }
}

impl std::hash::Hash for TestParameter {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        match self {
            TestParameter::Text(v) => v.hash(state),
            TestParameter::Bool(v) => v.hash(state),
            TestParameter::U64(v) => v.hash(state),
            TestParameter::I64(v) => v.hash(state),
            TestParameter::F64(v) => {
                state.write(&v.to_le_bytes());
            }
            TestParameter::Obj(map) => {
                for (k, v) in map {
                    state.write(k.as_bytes());
                    v.hash(state);
                }
            }
            TestParameter::Vec(v) => {
                for param in v {
                    param.hash(state);
                }
            }
            TestParameter::Null => state.write_u8(0),
        }
    }
}

impl Serialize for TestParameter {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            TestParameter::Text(v) => serializer.serialize_str(v),
            TestParameter::Bool(v) => serializer.serialize_bool(*v),
            TestParameter::U64(v) => serializer.serialize_u64(*v),
            TestParameter::I64(v) => serializer.serialize_i64(*v),
            TestParameter::F64(v) => serializer.serialize_f64(*v),
            TestParameter::Obj(m) => {
                let mut map = serializer.serialize_map(Some(m.len()))?;
                for (k, v) in m {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
            TestParameter::Vec(v) => {
                let mut seq = serializer.serialize_seq(Some(v.len()))?;
                for element in v {
                    seq.serialize_element(element)?;
                }
                seq.end()
            }
            TestParameter::Null => serializer.serialize_none(),
        }
    }
}

impl From<String> for TestParameter {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl TestParameter {
    pub fn replace_with_vars(&mut self, vars: &TestVariables) {
        match self {
            TestParameter::Text(v) => interpolate_text(v, vars),
            TestParameter::Obj(obj) => {
                for (_, p) in obj {
                    p.replace_with_vars(vars);
                }
            }
            TestParameter::Vec(v) => {
                for p in v {
                    p.replace_with_vars(vars);
                }
            }
            _ => return,
        }
    }

    pub fn replace_with_vars_and_lab(
        &mut self,
        vars: &TestVariables,
        lab_files: &BTreeMap<String, String>,
    ) {
        match self {
            TestParameter::Text(v) => interpolate_text_with_lab(v, vars, lab_files),
            TestParameter::Obj(obj) => {
                for (_, p) in obj {
                    p.replace_with_vars_and_lab(vars, lab_files);
                }
            }
            TestParameter::Vec(v) => {
                for p in v {
                    p.replace_with_vars_and_lab(vars, lab_files);
                }
            }
            _ => return,
        }
    }
}

pub fn interpolate_text(template: &mut String, vars: &TestVariables) {
    let mut search_from = 0;
    loop {
        if search_from >= template.len() {
            break;
        }
        let (rel_start, rel_end, owned_var) = {
            let slice = &template[search_from..];
            match get_next_variable_position(slice) {
                Some((s, e, v)) => (s, e, v.to_string()),
                None => break,
            }
        };
        let abs_start = search_from + rel_start;
        let abs_end = search_from + rel_end;
        match vars.0.get(owned_var.as_str()) {
            Some(value) => {
                let txt: String = match value.try_into() {
                    Ok(v) => {
                        let s: &str = v;
                        s.to_string()
                    }
                    Err(_) => {
                        log::warn!(
                            "Cannot interpolate '${{{}}}': variable is not a string type",
                            owned_var
                        );
                        search_from = abs_end;
                        continue;
                    }
                };
                *template = format!("{}{}{}", &template[..abs_start], txt, &template[abs_end..]);
                search_from = abs_start + txt.len();
            }
            None => {
                search_from = abs_end;
            }
        }
    }
}

pub fn interpolate_text_with_lab(
    template: &mut String,
    vars: &TestVariables,
    lab_files: &BTreeMap<String, String>,
) {
    let mut search_from = 0;
    loop {
        if search_from >= template.len() {
            break;
        }
        let (rel_start, rel_end, owned_var) = {
            let slice = &template[search_from..];
            match get_next_variable_position(slice) {
                Some((s, e, v)) => (s, e, v.to_string()),
                None => break,
            }
        };
        let abs_start = search_from + rel_start;
        let abs_end = search_from + rel_end;
        let txt_owned: String = if let Some(key) = owned_var.strip_prefix("lab:") {
            match lab_files.get(key) {
                Some(v) => v.clone(),
                None => {
                    search_from = abs_end;
                    continue;
                }
            }
        } else {
            match vars.0.get(owned_var.as_str()) {
                Some(value) => match value.try_into() {
                    Ok(v) => {
                        let s: &str = v;
                        s.to_string()
                    }
                    Err(_) => {
                        log::warn!(
                            "Cannot interpolate '${{{}}}': variable is not a string type",
                            owned_var
                        );
                        search_from = abs_end;
                        continue;
                    }
                },
                None => {
                    search_from = abs_end;
                    continue;
                }
            }
        };
        *template = format!(
            "{}{}{}",
            &template[..abs_start],
            txt_owned,
            &template[abs_end..]
        );
        search_from = abs_start + txt_owned.len();
    }
}

fn get_next_variable_position(template: &str) -> Option<(usize, usize, &str)> {
    let position = template.find("${")?;
    let end_position = match template[position + 2..].find('}') {
        Some(rel) => rel + position + 2,
        None => {
            log::warn!(
                "Variable interpolation: unclosed '${{' in template (no matching '}}' found)"
            );
            return None;
        }
    };
    let var = &template[position + 2..end_position];
    Some((position, end_position + 1, var))
}

#[test]
fn should_interpolate_lab_prefix_variables() {
    use std::collections::BTreeMap;
    let mut template = "path: ${lab:installer} and version: ${ver}".to_string();
    let mut vars = TestVariables::new();
    vars.insert("ver", TestParameter::Text("2.0".into()));
    let mut lab_files = BTreeMap::new();
    lab_files.insert("installer".to_string(), "C:\\tools\\app.exe".to_string());
    crate::parameters::interpolate_text_with_lab(&mut template, &vars, &lab_files);
    assert_eq!(template, "path: C:\\tools\\app.exe and version: 2.0");
}

#[test]
fn should_interpolate_plain_var_via_lab_function() {
    use std::collections::BTreeMap;
    let mut template = "value: ${my_var}".to_string();
    let mut vars = TestVariables::new();
    vars.insert("my_var", TestParameter::Text("hello".into()));
    let lab_files = BTreeMap::new();
    crate::parameters::interpolate_text_with_lab(&mut template, &vars, &lab_files);
    assert_eq!(template, "value: hello");
}

#[test]
#[cfg(target_os = "windows")]
fn should_interpolate_parameters() {
    let file_content = std::fs::read_to_string("./src/basic_scenario.yaml").unwrap();
    let basic_scene: crate::scenario::TestScenario = serde_yaml::from_str(&file_content).unwrap();
    let mut parameters: TestParameters = (&basic_scene.actions.get(0).unwrap().parameters).into();
    let variables: TestVariables = (&basic_scene.variables).into();
    parameters.replace_with_vars(&variables);
    let command: &str = parameters.get("command").unwrap().try_into().unwrap();
    assert_eq!(
        "C:\\Program Files\\program\\uninstaller.exe --force",
        command
    );
}

#[test]
fn should_interpolate_global_parameters() {
    let mut params = TestParameters::new();
    params.insert("path", TestParameter::Text("${base_dir}/bin".to_string()));
    params.insert(
        "label",
        TestParameter::Text("prefix-${name}-suffix".to_string()),
    );
    let mut vars = TestVariables::new();
    vars.insert("base_dir", TestParameter::Text("/opt/app".to_string()));
    vars.insert("name", TestParameter::Text("myapp".to_string()));
    params.replace_with_vars(&vars);
    let path: &str = params.get("path").unwrap().try_into().unwrap();
    let label: &str = params.get("label").unwrap().try_into().unwrap();
    assert_eq!(path, "/opt/app/bin");
    assert_eq!(label, "prefix-myapp-suffix");
}

#[test]
fn should_skip_unknown_variables_and_continue() {
    let mut params = TestParameters::new();
    params.insert(
        "msg",
        TestParameter::Text("${unknown} and ${known}".to_string()),
    );
    let mut vars = TestVariables::new();
    vars.insert("known", TestParameter::Text("world".to_string()));
    params.replace_with_vars(&vars);
    let msg: &str = params.get("msg").unwrap().try_into().unwrap();
    assert_eq!(msg, "${unknown} and world");
}

#[test]
fn duration_from_u64_parameter() {
    use std::time::Duration;
    let param = TestParameter::U64(30);
    let d: Duration = (&param).try_into().unwrap();
    assert_eq!(d, Duration::from_secs(30));
}

#[test]
fn duration_from_text_parameter() {
    use std::time::Duration;
    let param = TestParameter::Text("2m".into());
    let d: Duration = (&param).try_into().unwrap();
    assert_eq!(d, Duration::from_secs(120));
}

#[test]
fn duration_from_bool_parameter_fails() {
    use std::time::Duration;
    let param = TestParameter::Bool(true);
    let result: Result<Duration, _> = (&param).try_into();
    assert!(result.is_err());
}

#[test]
fn scenario_parameters_merge_overrides_and_retains_base() {
    let mut base = ScenarioParameters::default();
    base.global
        .insert("shared", TestParameter::Text("base".into()));
    base.global
        .insert("only_base", TestParameter::Text("kept".into()));

    let mut overrides = ScenarioParameters::default();
    overrides
        .global
        .insert("shared", TestParameter::Text("override".into()));
    overrides
        .global
        .insert("only_override", TestParameter::Text("new".into()));

    let merged = base.merge_with(&overrides);
    let shared: &str = merged.global.get("shared").unwrap().try_into().unwrap();
    let only_base: &str = merged.global.get("only_base").unwrap().try_into().unwrap();
    let only_override: &str = merged
        .global
        .get("only_override")
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(shared, "override");
    assert_eq!(only_base, "kept");
    assert_eq!(only_override, "new");
}
