use std::{collections::HashMap, str};

use anyhow::{Context, Result, bail, ensure};
use axum::http::{HeaderMap, StatusCode, header};
use bytes::Bytes;
use quick_xml::{Reader, events::Event};
use regress::Regex;
use serde_json::{Map, Value};
use serde_json_path::{JsonPath, PathElement};
use sxd_xpath::{Context as XPathContext, Factory, Value as XPathValue};

use crate::{
    auth::digest,
    config::{self, Phase},
    origin::{date_now, insert_header},
};

#[derive(Default)]
pub(crate) struct Bff {
    phases: HashMap<Phase, Vec<(Regex, Action)>>,
}

enum Action {
    SetHeaders(HeaderMap),
    DeleteHeaders(Vec<header::HeaderName>),
    SetDates,
    CacheControl(HashMap<String, header::HeaderValue>),
    JsonPaths {
        paths: Vec<JsonPath>,
        keep: bool,
    },
    Fingerprint {
        selector: Selector,
        algorithm: String,
        encoding: String,
    },
}

enum Selector {
    Sax(Vec<String>),
    XPath {
        expressions: Vec<String>,
        namespaces: Vec<(String, String)>,
    },
}

impl Bff {
    pub fn new(settings: Option<config::Bff>) -> Result<Self> {
        let Some(settings) = settings.filter(|settings| settings.enabled) else {
            return Ok(Self::default());
        };
        ensure!(
            settings.actions_libraries.is_empty(),
            "JavaScript BFF action libraries require a Rust implementation"
        );
        let mut phases: HashMap<_, Vec<_>> = HashMap::new();
        for transformation in settings.transformations {
            let re = Regex::new(&transformation.url_pattern)
                .map_err(|error| anyhow::anyhow!("{error}"))
                .with_context(|| {
                    format!("Invalid BFF URL pattern {}", transformation.url_pattern)
                })?;
            for action in transformation.actions {
                let compiled = Action::new(&action.uses, &action.with)?;
                phases
                    .entry(action.phase)
                    .or_default()
                    .push((re.clone(), compiled));
            }
        }
        Ok(Self { phases })
    }

    pub fn apply(
        &self,
        phase: Phase,
        path: &str,
        status: Option<StatusCode>,
        headers: &mut HeaderMap,
        body: &mut Bytes,
    ) -> Result<Option<String>> {
        let Some(actions) = self.phases.get(&phase) else {
            return Ok(None);
        };
        if !matches!(phase, Phase::CacheKeyGeneration | Phase::VariantsTracker)
            && crate::cache::directives(headers).contains_key("no-transform")
        {
            return Ok(None);
        }
        let mut fingerprint = None;
        for (regex, action) in actions {
            if !regex.find(path).is_some() {
                continue;
            }
            match action {
                Action::SetHeaders(values) => {
                    for name in values.keys() {
                        headers.remove(name);
                        for value in values.get_all(name) {
                            headers.append(name.clone(), value.clone());
                        }
                    }
                }
                Action::DeleteHeaders(names) => {
                    for name in names {
                        headers.remove(name);
                    }
                }
                Action::SetDates => {
                    let date = date_now();
                    headers.insert(header::DATE, date.clone());
                    headers.insert(header::LAST_MODIFIED, date);
                }
                Action::CacheControl(rules) => {
                    if let Some(status) = status
                        && let Some(value) = rules
                            .get(status.as_str())
                            .or_else(|| rules.get(&format!("{}xx", status.as_u16() / 100)))
                    {
                        headers.insert(header::CACHE_CONTROL, value.clone());
                    }
                }
                Action::JsonPaths { paths, keep } => {
                    if let Ok(value) = serde_json::from_slice(body) {
                        let transformed = if *keep {
                            keep_json(value, paths)
                        } else {
                            delete_json(value, paths)
                        };
                        *body = serde_json::to_vec(&transformed)?.into();
                        headers.remove(header::CONTENT_LENGTH);
                    }
                }
                Action::Fingerprint {
                    selector,
                    algorithm,
                    encoding,
                } => {
                    if let Some(text) = selector.text(body) {
                        fingerprint = Some(if algorithm.is_empty() {
                            text
                        } else {
                            digest(algorithm, encoding, text.as_bytes())?
                        });
                    }
                }
            }
        }
        Ok(fingerprint)
    }
}

impl Action {
    fn new(name: &str, params: &Value) -> Result<Self> {
        Ok(match name {
            "headers:setHeaders" => {
                let mut headers = HeaderMap::new();
                for (name, value) in params.as_object().into_iter().flatten() {
                    insert_header(&mut headers, name, value)?;
                }
                Self::SetHeaders(headers)
            }
            "headers:deleteHeaders" => Self::DeleteHeaders(
                params
                    .as_object()
                    .into_iter()
                    .flat_map(Map::keys)
                    .map(|name| header::HeaderName::from_bytes(name.as_bytes()))
                    .collect::<Result<_, _>>()?,
            ),
            "headers:setLastModifiedAndDateHeaders" => Self::SetDates,
            "headers:setCacheControlByStatusCode" => Self::CacheControl(
                params["statusCodeRules"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(name, value)| {
                        Some((name.to_ascii_lowercase(), value.as_str()?.parse().ok()?))
                    })
                    .collect(),
            ),
            "json:deleteJsonPaths" | "json:keepJsonPaths" => Self::JsonPaths {
                paths: strings(&params["jsonpaths"])
                    .into_iter()
                    .filter_map(|path| JsonPath::parse(path).ok())
                    .collect(),
                keep: name == "json:keepJsonPaths",
            },
            "xmlsax:xmlBodyFingerprint" | "xmlxpath:xpathBodyFingerprint" => Self::Fingerprint {
                selector: if name.starts_with("xmlsax:") {
                    Selector::Sax(
                        strings(&params["elements"])
                            .into_iter()
                            .map(str::to_owned)
                            .collect(),
                    )
                } else {
                    Selector::XPath {
                        expressions: strings(&params["xpaths"])
                            .into_iter()
                            .map(str::to_owned)
                            .collect(),
                        namespaces: params["namespaces"]
                            .as_object()
                            .into_iter()
                            .flatten()
                            .filter_map(|(prefix, uri)| {
                                Some((prefix.clone(), uri.as_str()?.to_owned()))
                            })
                            .collect(),
                    }
                },
                algorithm: params["algorithm"].as_str().unwrap_or("md5").to_owned(),
                encoding: params["encoding"].as_str().unwrap_or("hex").to_owned(),
            },
            _ => bail!("Unknown BFF action {name}"),
        })
    }
}

fn strings(params: &Value) -> Vec<&str> {
    params
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn delete_json(mut body: Value, paths: &[JsonPath]) -> Value {
    for path in paths {
        let pointers: Vec<_> = path
            .query_located(&body)
            .locations()
            .map(|location| location.to_json_pointer())
            .collect();
        for pointer in pointers {
            let Some((parent, member)) = pointer.rsplit_once('/') else {
                continue;
            };
            match body.pointer_mut(parent) {
                Some(Value::Object(object)) => {
                    object.shift_remove(&member.replace("~1", "/").replace("~0", "~"));
                }
                Some(Value::Array(array)) => {
                    // Deleting a JavaScript array index leaves a hole serialized as null.
                    if let Some(value) = member.parse::<usize>().ok().and_then(|i| array.get_mut(i))
                    {
                        *value = Value::Null;
                    }
                }
                _ => {}
            }
        }
    }
    body
}

fn keep_json(body: Value, paths: &[JsonPath]) -> Value {
    let mut result = Value::Object(Map::new());
    for path in paths {
        for node in path.query_located(&body) {
            let mut current = &mut result;
            for part in node.location().iter() {
                let key = match part {
                    PathElement::Name(name) => (*name).to_owned(),
                    PathElement::Index(index) => index.to_string(),
                };
                if !current.is_object() {
                    *current = Value::Object(Map::new());
                }
                current = &mut current[key];
            }
            if !node.location().is_empty() {
                *current = node.node().clone();
            }
        }
    }
    result
}

impl Selector {
    fn text(&self, body: &[u8]) -> Option<String> {
        match self {
            Self::Sax(elements) => sax_text(body, elements),
            Self::XPath {
                expressions,
                namespaces,
            } => xpath_text(body, expressions, namespaces),
        }
    }
}

fn sax_text(body: &[u8], elements: &[String]) -> Option<String> {
    if elements.is_empty() {
        return None;
    }
    let mut reader = Reader::from_reader(body);
    reader.config_mut().expand_empty_elements = true;
    let mut stack = Vec::new();
    let mut parts = Vec::new();
    loop {
        match reader.read_event().ok()? {
            Event::Start(element) => {
                let name = element.name();
                let capture = elements
                    .iter()
                    .any(|candidate| candidate.as_bytes() == name.as_ref());
                stack.push(capture.then(String::new));
            }
            Event::End(_) => {
                if let Some(Some(text)) = stack.pop() {
                    parts.push(text);
                }
            }
            Event::Text(text) => {
                let text = text.xml_content().ok()?;
                for value in stack.iter_mut().flatten() {
                    value.push_str(&text);
                }
            }
            Event::CData(text) => {
                let text = text.xml_content().ok()?;
                for value in stack.iter_mut().flatten() {
                    value.push_str(&text);
                }
            }
            Event::GeneralRef(reference) => {
                if let Some(character) = reference.resolve_char_ref().ok()? {
                    for value in stack.iter_mut().flatten() {
                        value.push(character);
                    }
                } else {
                    let name = reference.decode().ok()?;
                    let text = quick_xml::escape::resolve_predefined_entity(&name)?;
                    for value in stack.iter_mut().flatten() {
                        value.push_str(text);
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    (!parts.is_empty()).then(|| parts.concat())
}

fn xpath_text(
    body: &[u8],
    expressions: &[String],
    namespaces: &[(String, String)],
) -> Option<String> {
    if expressions.is_empty() {
        return None;
    }
    let package = sxd_document::parser::parse(str::from_utf8(body).ok()?).ok()?;
    let doc = package.as_document();
    let mut context = XPathContext::new();
    for (prefix, uri) in namespaces {
        context.set_namespace(prefix, uri);
    }
    let factory = Factory::new();
    let mut parts = Vec::new();
    for expression in expressions {
        let Some(value) = factory
            .build(expression)
            .ok()
            .flatten()
            .and_then(|xpath| xpath.evaluate(&context, doc.root()).ok())
        else {
            continue;
        };
        match value {
            XPathValue::Nodeset(nodes) => parts.extend(
                nodes
                    .document_order()
                    .iter()
                    .map(|node| node.string_value()),
            ),
            value => parts.push(value.string()),
        }
    }
    (!parts.is_empty()).then(|| parts.concat())
}
