//! Typed, closed-surface builder for the Google Calendar and Tasks REST APIs.
//!
//! This module builds requests only. It never accepts a caller-selected URL or
//! host, and it does not attach credentials or perform network I/O.

use serde_json::{Map, Value};
use std::fmt;

const MAX_RESOURCE_ID_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GoogleOperation {
    CalendarList,
    CalendarGet,
    CalendarInsert,
    EventsList,
    EventGet,
    TaskListsList,
    TaskListGet,
    TasksList,
    TaskGet,
    EventInsert,
    EventPatch,
    EventDelete,
    TaskListInsert,
    TaskListPatch,
    TaskListDelete,
    TaskInsert,
    TaskPatch,
    TaskMove,
    TaskReorder,
    TaskDelete,
}

impl GoogleOperation {
    pub const ALL: [Self; 20] = [
        Self::CalendarList,
        Self::CalendarGet,
        Self::CalendarInsert,
        Self::EventsList,
        Self::EventGet,
        Self::TaskListsList,
        Self::TaskListGet,
        Self::TasksList,
        Self::TaskGet,
        Self::EventInsert,
        Self::EventPatch,
        Self::EventDelete,
        Self::TaskListInsert,
        Self::TaskListPatch,
        Self::TaskListDelete,
        Self::TaskInsert,
        Self::TaskPatch,
        Self::TaskMove,
        Self::TaskReorder,
        Self::TaskDelete,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CalendarList => "calendar.calendarList.list",
            Self::CalendarGet => "calendar.calendarList.get",
            Self::CalendarInsert => "calendar.calendars.insert",
            Self::EventsList => "calendar.events.list",
            Self::EventGet => "calendar.events.get",
            Self::TaskListsList => "tasks.tasklists.list",
            Self::TaskListGet => "tasks.tasklists.get",
            Self::TasksList => "tasks.tasks.list",
            Self::TaskGet => "tasks.tasks.get",
            Self::EventInsert => "calendar.events.insert",
            Self::EventPatch => "calendar.events.patch",
            Self::EventDelete => "calendar.events.delete",
            Self::TaskListInsert => "tasks.tasklists.insert",
            Self::TaskListPatch => "tasks.tasklists.patch",
            Self::TaskListDelete => "tasks.tasklists.delete",
            Self::TaskInsert => "tasks.tasks.insert",
            Self::TaskPatch => "tasks.tasks.patch",
            Self::TaskMove => "tasks.tasks.move",
            Self::TaskReorder => "tasks.tasks.reorder",
            Self::TaskDelete => "tasks.tasks.delete",
        }
    }

    const fn uses_calendar_api(self) -> bool {
        matches!(
            self,
            Self::CalendarList
                | Self::CalendarGet
                | Self::CalendarInsert
                | Self::EventsList
                | Self::EventGet
                | Self::EventInsert
                | Self::EventPatch
                | Self::EventDelete
        )
    }
}

impl TryFrom<&str> for GoogleOperation {
    type Error = GoogleRequestError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::ALL
            .into_iter()
            .find(|operation| operation.as_str() == value)
            .ok_or(GoogleRequestError::UnsupportedOperation)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Patch,
    Delete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MutationAuthorization {
    UserSave,
    UserCompletionToggle,
    ConfirmedDelete,
    Cancelled,
}

impl HttpMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoogleRequestError {
    UnsupportedOperation,
    ForbiddenOperation,
    InvalidInput(&'static str),
    Serialization,
}

impl fmt::Display for GoogleRequestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedOperation => formatter.write_str("unsupported Google operation"),
            Self::ForbiddenOperation => {
                formatter.write_str("Google request is outside the allowlist")
            }
            Self::InvalidInput(field) => write!(formatter, "invalid Google request field: {field}"),
            Self::Serialization => {
                formatter.write_str("Google request body could not be serialized")
            }
        }
    }
}

impl std::error::Error for GoogleRequestError {}

/// A request whose operation name came from an external boundary.
/// Parameters and JSON body remain untrusted until `GoogleRequestBuilder::build`.
#[derive(Clone, Debug, PartialEq)]
pub struct GoogleRequest {
    operation: GoogleOperation,
    params: Value,
    body: Option<Value>,
    authorization: Option<MutationAuthorization>,
}

impl GoogleRequest {
    pub fn from_untrusted(
        operation: &str,
        params: Value,
        body: Option<Value>,
        authorization: Option<MutationAuthorization>,
    ) -> Result<Self, GoogleRequestError> {
        Ok(Self {
            operation: GoogleOperation::try_from(operation)?,
            params,
            body,
            authorization,
        })
    }

    pub fn new(operation: GoogleOperation, params: Value, body: Option<Value>) -> Self {
        Self {
            operation,
            params,
            body,
            authorization: None,
        }
    }

    pub fn authorized(
        operation: GoogleOperation,
        params: Value,
        body: Option<Value>,
        authorization: MutationAuthorization,
    ) -> Self {
        Self {
            operation,
            params,
            body,
            authorization: Some(authorization),
        }
    }

    pub const fn operation(&self) -> GoogleOperation {
        self.operation
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltGoogleRequest {
    pub method: HttpMethod,
    pub url: String,
    pub body: Option<Vec<u8>>,
}

#[derive(Clone, Copy)]
enum BodyKind {
    None,
    Event,
    Calendar,
    TaskList,
    TaskInsert,
    TaskPatch,
}

struct Route {
    path: Vec<String>,
    allowed_params: &'static [&'static str],
    path_params: Vec<&'static str>,
    method: HttpMethod,
    body_kind: BodyKind,
}

impl Route {
    fn new(
        method: HttpMethod,
        body_kind: BodyKind,
        allowed_params: &'static [&'static str],
    ) -> Self {
        Self {
            path: Vec::new(),
            allowed_params,
            path_params: Vec::new(),
            method,
            body_kind,
        }
    }

    fn add_id(
        &mut self,
        params: &Map<String, Value>,
        key: &'static str,
    ) -> Result<(), GoogleRequestError> {
        let value = params
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty() && value.len() <= MAX_RESOURCE_ID_BYTES)
            .ok_or(GoogleRequestError::InvalidInput("resource_identity"))?;
        self.path.push(value.to_owned());
        self.path_params.push(key);
        Ok(())
    }
}

pub struct GoogleRequestBuilder;

impl GoogleRequestBuilder {
    pub fn build(request: &GoogleRequest) -> Result<BuiltGoogleRequest, GoogleRequestError> {
        let params = request
            .params
            .as_object()
            .ok_or(GoogleRequestError::ForbiddenOperation)?;
        let route = make_route(request.operation, params)?;

        if params
            .keys()
            .any(|key| !route.allowed_params.contains(&key.as_str()))
        {
            return Err(GoogleRequestError::ForbiddenOperation);
        }

        validate_query_params(params, &route.path_params)?;
        validate_body(request.operation, request.body.as_ref(), route.body_kind)?;
        validate_authorization(
            request.operation,
            request.authorization,
            request.body.as_ref(),
        )?;

        let calendar_api = request.operation.uses_calendar_api();
        let (host, prefix) = if calendar_api {
            ("www.googleapis.com", "/calendar/v3")
        } else {
            ("tasks.googleapis.com", "/tasks/v1")
        };

        let mut url = format!("https://{host}{prefix}");
        url.push('/');
        for (index, segment) in route.path.iter().enumerate() {
            if index > 0 {
                url.push('/');
            }
            // Google requires the literal @me alias in this one fixed route.
            // User-supplied path segments always use RFC 3986 encoding.
            if !calendar_api
                && index == 1
                && route.path.first().is_some_and(|first| first == "users")
                && segment == "@me"
            {
                url.push_str("@me");
            } else {
                url.push_str(&percent_encode(segment));
            }
        }

        let mut query = Vec::new();
        for (key, value) in params {
            if route.path_params.contains(&key.as_str()) {
                continue;
            }
            query.push(format!(
                "{}={}",
                percent_encode(key),
                percent_encode(&query_value(value)?)
            ));
        }
        if !query.is_empty() {
            url.push('?');
            url.push_str(&query.join("&"));
        }

        let body = request
            .body
            .as_ref()
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|_| GoogleRequestError::Serialization)?;

        Ok(BuiltGoogleRequest {
            method: route.method,
            url,
            body,
        })
    }
}

fn validate_authorization(
    operation: GoogleOperation,
    authorization: Option<MutationAuthorization>,
    body: Option<&Value>,
) -> Result<(), GoogleRequestError> {
    use GoogleOperation as Op;
    use MutationAuthorization as Auth;

    let allowed = match operation {
        Op::CalendarList
        | Op::CalendarGet
        | Op::EventsList
        | Op::EventGet
        | Op::TaskListsList
        | Op::TaskListGet
        | Op::TasksList
        | Op::TaskGet => authorization.is_none(),
        Op::EventDelete | Op::TaskListDelete | Op::TaskDelete => {
            authorization == Some(Auth::ConfirmedDelete)
        }
        Op::TaskPatch => match authorization {
            Some(Auth::UserSave) => true,
            Some(Auth::UserCompletionToggle) => body
                .and_then(Value::as_object)
                .is_some_and(|object| object.len() == 1 && object.contains_key("status")),
            _ => false,
        },
        Op::CalendarInsert
        | Op::EventInsert
        | Op::EventPatch
        | Op::TaskListInsert
        | Op::TaskListPatch
        | Op::TaskInsert
        | Op::TaskMove
        | Op::TaskReorder => authorization == Some(Auth::UserSave),
    };

    if allowed {
        Ok(())
    } else {
        Err(GoogleRequestError::ForbiddenOperation)
    }
}

fn make_route(
    operation: GoogleOperation,
    params: &Map<String, Value>,
) -> Result<Route, GoogleRequestError> {
    use GoogleOperation as Op;
    use HttpMethod as Method;

    let mut route = match operation {
        Op::CalendarList => Route::new(Method::Get, BodyKind::None, &["pageToken", "maxResults"]),
        Op::CalendarGet => Route::new(Method::Get, BodyKind::None, &["calendarId"]),
        Op::CalendarInsert => Route::new(Method::Post, BodyKind::Calendar, &[]),
        Op::EventsList => Route::new(
            Method::Get,
            BodyKind::None,
            &[
                "calendarId",
                "timeMin",
                "timeMax",
                "timeZone",
                "singleEvents",
                "orderBy",
                "maxResults",
                "pageToken",
            ],
        ),
        Op::EventGet => Route::new(Method::Get, BodyKind::None, &["calendarId", "eventId"]),
        Op::TaskListsList => Route::new(Method::Get, BodyKind::None, &["pageToken", "maxResults"]),
        Op::TaskListGet => Route::new(Method::Get, BodyKind::None, &["tasklist"]),
        Op::TasksList => Route::new(
            Method::Get,
            BodyKind::None,
            &[
                "tasklist",
                "showCompleted",
                "showHidden",
                "showDeleted",
                "maxResults",
                "pageToken",
            ],
        ),
        Op::TaskGet => Route::new(Method::Get, BodyKind::None, &["tasklist", "task"]),
        Op::EventInsert => Route::new(
            Method::Post,
            BodyKind::Event,
            &["calendarId", "sendUpdates"],
        ),
        Op::EventPatch => Route::new(Method::Patch, BodyKind::Event, &["calendarId", "eventId"]),
        Op::EventDelete => Route::new(Method::Delete, BodyKind::None, &["calendarId", "eventId"]),
        Op::TaskListInsert => Route::new(Method::Post, BodyKind::TaskList, &[]),
        Op::TaskListPatch => Route::new(Method::Patch, BodyKind::TaskList, &["tasklist"]),
        Op::TaskListDelete => Route::new(Method::Delete, BodyKind::None, &["tasklist"]),
        Op::TaskInsert => Route::new(Method::Post, BodyKind::TaskInsert, &["tasklist"]),
        Op::TaskPatch => Route::new(Method::Patch, BodyKind::TaskPatch, &["tasklist", "task"]),
        Op::TaskMove => Route::new(
            Method::Post,
            BodyKind::None,
            &["tasklist", "task", "destinationTasklist"],
        ),
        Op::TaskReorder => Route::new(
            Method::Post,
            BodyKind::None,
            &["tasklist", "task", "previous", "parent"],
        ),
        Op::TaskDelete => Route::new(Method::Delete, BodyKind::None, &["tasklist", "task"]),
    };

    match operation {
        Op::CalendarList => route
            .path
            .extend(["users", "me", "calendarList"].map(str::to_owned)),
        Op::CalendarGet => {
            route
                .path
                .extend(["users", "me", "calendarList"].map(str::to_owned));
            route.add_id(params, "calendarId")?;
        }
        Op::CalendarInsert => route.path.push("calendars".to_owned()),
        Op::EventsList => {
            route.path.push("calendars".to_owned());
            route.add_id(params, "calendarId")?;
            route.path.push("events".to_owned());
        }
        Op::EventGet | Op::EventPatch | Op::EventDelete | Op::EventInsert => {
            route.path.push("calendars".to_owned());
            route.add_id(params, "calendarId")?;
            route.path.push("events".to_owned());
            if matches!(operation, Op::EventGet | Op::EventPatch | Op::EventDelete) {
                route.add_id(params, "eventId")?;
            }
        }
        Op::TaskListsList
        | Op::TaskListGet
        | Op::TaskListInsert
        | Op::TaskListPatch
        | Op::TaskListDelete => {
            route
                .path
                .extend(["users", "@me", "lists"].map(str::to_owned));
            if matches!(
                operation,
                Op::TaskListGet | Op::TaskListPatch | Op::TaskListDelete
            ) {
                route.add_id(params, "tasklist")?;
            }
        }
        Op::TasksList
        | Op::TaskGet
        | Op::TaskInsert
        | Op::TaskPatch
        | Op::TaskMove
        | Op::TaskReorder
        | Op::TaskDelete => {
            route.path.push("lists".to_owned());
            route.add_id(params, "tasklist")?;
            route.path.push("tasks".to_owned());
            if matches!(
                operation,
                Op::TaskGet | Op::TaskPatch | Op::TaskMove | Op::TaskReorder | Op::TaskDelete
            ) {
                route.add_id(params, "task")?;
            }
            if matches!(operation, Op::TaskMove | Op::TaskReorder) {
                route.path.push("move".to_owned());
            }
        }
    }

    if operation == Op::EventInsert
        && params.get("sendUpdates") != Some(&Value::String("none".to_owned()))
    {
        return Err(GoogleRequestError::ForbiddenOperation);
    }

    if operation == Op::TaskMove {
        let source = params.get("tasklist").and_then(Value::as_str);
        let destination = params.get("destinationTasklist").and_then(Value::as_str);
        if destination.is_none_or(str::is_empty) || source == destination {
            return Err(GoogleRequestError::InvalidInput("destinationTasklist"));
        }
    }

    if operation == Op::TaskReorder {
        if let Some(previous) = params.get("previous") {
            let previous = previous
                .as_str()
                .filter(|value| !value.is_empty())
                .ok_or(GoogleRequestError::InvalidInput("previous"))?;
            if params
                .get("task")
                .and_then(Value::as_str)
                .is_some_and(|task| task == previous)
            {
                return Err(GoogleRequestError::InvalidInput("previous"));
            }
        }
        if let Some(parent) = params.get("parent") {
            parent
                .as_str()
                .filter(|value| !value.is_empty())
                .ok_or(GoogleRequestError::InvalidInput("parent"))?;
        }
    }

    Ok(route)
}

fn validate_query_params(
    params: &Map<String, Value>,
    path_params: &[&str],
) -> Result<(), GoogleRequestError> {
    for (key, value) in params {
        if path_params.contains(&key.as_str()) {
            continue;
        }
        match key.as_str() {
            "singleEvents" | "showCompleted" | "showHidden" | "showDeleted" => {
                if !value.is_boolean() {
                    return Err(GoogleRequestError::ForbiddenOperation);
                }
            }
            "maxResults" => {
                let Some(number) = value.as_number() else {
                    return Err(GoogleRequestError::ForbiddenOperation);
                };
                if !(number.is_i64() || number.is_u64())
                    || number
                        .as_u64()
                        .is_none_or(|value| !(1..=250).contains(&value))
                {
                    return Err(GoogleRequestError::ForbiddenOperation);
                }
            }
            "pageToken"
            | "timeMin"
            | "timeMax"
            | "timeZone"
            | "orderBy"
            | "destinationTasklist"
            | "sendUpdates"
            | "previous"
            | "parent" => {
                if value.as_str().is_none_or(str::is_empty) {
                    return Err(GoogleRequestError::ForbiddenOperation);
                }
            }
            _ => return Err(GoogleRequestError::ForbiddenOperation),
        }
    }
    Ok(())
}

fn validate_body(
    operation: GoogleOperation,
    body: Option<&Value>,
    body_kind: BodyKind,
) -> Result<(), GoogleRequestError> {
    let required = !matches!(body_kind, BodyKind::None);
    if required != body.is_some() {
        return Err(GoogleRequestError::ForbiddenOperation);
    }
    let Some(body) = body else {
        return Ok(());
    };
    let object = body
        .as_object()
        .filter(|object| !object.is_empty())
        .ok_or(GoogleRequestError::ForbiddenOperation)?;

    let allowed: &[&str] = match body_kind {
        BodyKind::None => &[],
        BodyKind::Event => &["summary", "description", "location", "start", "end"],
        BodyKind::Calendar => &["summary", "timeZone"],
        BodyKind::TaskList => &["title"],
        BodyKind::TaskInsert | BodyKind::TaskPatch => &["title", "notes", "due", "status"],
    };
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(GoogleRequestError::ForbiddenOperation);
    }

    for (key, value) in object {
        match (body_kind, key.as_str()) {
            (BodyKind::Event, "start" | "end") => validate_event_time(value)?,
            (BodyKind::TaskPatch, "due") if value.is_null() => {}
            (BodyKind::Event, _) | (BodyKind::Calendar, _) | (BodyKind::TaskList, _) => {
                if !value.is_string() {
                    return Err(GoogleRequestError::ForbiddenOperation);
                }
            }
            (BodyKind::TaskInsert | BodyKind::TaskPatch, "status") => {
                if !matches!(value.as_str(), Some("completed" | "needsAction")) {
                    return Err(GoogleRequestError::ForbiddenOperation);
                }
            }
            (BodyKind::TaskInsert | BodyKind::TaskPatch, _) => {
                if !value.is_string() {
                    return Err(GoogleRequestError::ForbiddenOperation);
                }
            }
            (BodyKind::None, _) => return Err(GoogleRequestError::ForbiddenOperation),
        }
    }

    // The operation matters for task due clearing: task inserts omit due when
    // absent, while task patches use explicit JSON null to clear an existing due.
    if operation == GoogleOperation::TaskInsert && object.get("due").is_some_and(Value::is_null) {
        return Err(GoogleRequestError::ForbiddenOperation);
    }
    Ok(())
}

fn validate_event_time(value: &Value) -> Result<(), GoogleRequestError> {
    let object = value
        .as_object()
        .ok_or(GoogleRequestError::ForbiddenOperation)?;
    if object
        .keys()
        .any(|key| !["date", "dateTime", "timeZone"].contains(&key.as_str()))
        || object.values().any(|value| !value.is_string())
    {
        return Err(GoogleRequestError::ForbiddenOperation);
    }
    Ok(())
}

fn query_value(value: &Value) -> Result<String, GoogleRequestError> {
    match value {
        Value::String(value) => Ok(value.clone()),
        Value::Bool(value) => Ok(value.to_string()),
        Value::Number(value) if value.is_i64() || value.is_u64() => Ok(value.to_string()),
        _ => Err(GoogleRequestError::ForbiddenOperation),
    }
}

fn percent_encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::{
        BuiltGoogleRequest, GoogleOperation as Op, GoogleRequest, GoogleRequestBuilder,
        GoogleRequestError, HttpMethod, MutationAuthorization as Auth,
    };
    use serde_json::{Value, json};

    type ValidRequestFixture = (
        Op,
        Value,
        Option<Value>,
        HttpMethod,
        &'static str,
        &'static str,
        bool,
    );

    fn build(operation: Op, params: Value, body: Option<Value>) -> BuiltGoogleRequest {
        let authorization = match operation {
            Op::EventDelete | Op::TaskListDelete | Op::TaskDelete => Some(Auth::ConfirmedDelete),
            Op::CalendarInsert
            | Op::EventInsert
            | Op::EventPatch
            | Op::TaskListInsert
            | Op::TaskListPatch
            | Op::TaskInsert
            | Op::TaskPatch
            | Op::TaskMove
            | Op::TaskReorder => Some(Auth::UserSave),
            _ => None,
        };
        let request = match authorization {
            Some(authorization) => {
                GoogleRequest::authorized(operation, params, body, authorization)
            }
            None => GoogleRequest::new(operation, params, body),
        };
        GoogleRequestBuilder::build(&request).expect("synthetic request should be valid")
    }

    fn valid_requests() -> Vec<ValidRequestFixture> {
        vec![
            (
                Op::CalendarList,
                json!({"pageToken":"p","maxResults":250}),
                None,
                HttpMethod::Get,
                "www.googleapis.com",
                "calendar/v3/users/me/calendarList",
                false,
            ),
            (
                Op::CalendarGet,
                json!({"calendarId":"c"}),
                None,
                HttpMethod::Get,
                "www.googleapis.com",
                "calendar/v3/users/me/calendarList/c",
                false,
            ),
            (
                Op::CalendarInsert,
                json!({}),
                Some(json!({"summary":"Work","timeZone":"UTC"})),
                HttpMethod::Post,
                "www.googleapis.com",
                "calendar/v3/calendars",
                true,
            ),
            (
                Op::EventsList,
                json!({"calendarId":"c","timeMin":"2026-01-01T00:00:00Z","timeMax":"2026-01-02T00:00:00Z","timeZone":"UTC","singleEvents":true,"orderBy":"startTime","maxResults":250}),
                None,
                HttpMethod::Get,
                "www.googleapis.com",
                "calendar/v3/calendars/c/events",
                false,
            ),
            (
                Op::EventGet,
                json!({"calendarId":"c","eventId":"e"}),
                None,
                HttpMethod::Get,
                "www.googleapis.com",
                "calendar/v3/calendars/c/events/e",
                false,
            ),
            (
                Op::TaskListsList,
                json!({"pageToken":"p","maxResults":100}),
                None,
                HttpMethod::Get,
                "tasks.googleapis.com",
                "tasks/v1/users/@me/lists",
                false,
            ),
            (
                Op::TaskListGet,
                json!({"tasklist":"l"}),
                None,
                HttpMethod::Get,
                "tasks.googleapis.com",
                "tasks/v1/users/@me/lists/l",
                false,
            ),
            (
                Op::TasksList,
                json!({"tasklist":"l","showCompleted":true,"showHidden":true,"showDeleted":false,"maxResults":100}),
                None,
                HttpMethod::Get,
                "tasks.googleapis.com",
                "tasks/v1/lists/l/tasks",
                false,
            ),
            (
                Op::TaskGet,
                json!({"tasklist":"l","task":"t"}),
                None,
                HttpMethod::Get,
                "tasks.googleapis.com",
                "tasks/v1/lists/l/tasks/t",
                false,
            ),
            (
                Op::EventInsert,
                json!({"calendarId":"c","sendUpdates":"none"}),
                Some(json!({"summary":"Meeting"})),
                HttpMethod::Post,
                "www.googleapis.com",
                "calendar/v3/calendars/c/events",
                true,
            ),
            (
                Op::EventPatch,
                json!({"calendarId":"c","eventId":"e"}),
                Some(json!({"summary":"Meeting"})),
                HttpMethod::Patch,
                "www.googleapis.com",
                "calendar/v3/calendars/c/events/e",
                true,
            ),
            (
                Op::EventDelete,
                json!({"calendarId":"c","eventId":"e"}),
                None,
                HttpMethod::Delete,
                "www.googleapis.com",
                "calendar/v3/calendars/c/events/e",
                false,
            ),
            (
                Op::TaskListInsert,
                json!({}),
                Some(json!({"title":"Personal"})),
                HttpMethod::Post,
                "tasks.googleapis.com",
                "tasks/v1/users/@me/lists",
                true,
            ),
            (
                Op::TaskListPatch,
                json!({"tasklist":"l"}),
                Some(json!({"title":"Personal"})),
                HttpMethod::Patch,
                "tasks.googleapis.com",
                "tasks/v1/users/@me/lists/l",
                true,
            ),
            (
                Op::TaskListDelete,
                json!({"tasklist":"l"}),
                None,
                HttpMethod::Delete,
                "tasks.googleapis.com",
                "tasks/v1/users/@me/lists/l",
                false,
            ),
            (
                Op::TaskInsert,
                json!({"tasklist":"l"}),
                Some(json!({"title":"Task","status":"needsAction"})),
                HttpMethod::Post,
                "tasks.googleapis.com",
                "tasks/v1/lists/l/tasks",
                true,
            ),
            (
                Op::TaskPatch,
                json!({"tasklist":"l","task":"t"}),
                Some(json!({"due":null})),
                HttpMethod::Patch,
                "tasks.googleapis.com",
                "tasks/v1/lists/l/tasks/t",
                true,
            ),
            (
                Op::TaskMove,
                json!({"tasklist":"l","task":"t","destinationTasklist":"other"}),
                None,
                HttpMethod::Post,
                "tasks.googleapis.com",
                "tasks/v1/lists/l/tasks/t/move",
                false,
            ),
            (
                Op::TaskReorder,
                json!({"tasklist":"l","task":"t","parent":"p","previous":"before"}),
                None,
                HttpMethod::Post,
                "tasks.googleapis.com",
                "tasks/v1/lists/l/tasks/t/move",
                false,
            ),
            (
                Op::TaskDelete,
                json!({"tasklist":"l","task":"t"}),
                None,
                HttpMethod::Delete,
                "tasks.googleapis.com",
                "tasks/v1/lists/l/tasks/t",
                false,
            ),
        ]
    }

    #[test]
    fn all_twenty_operations_use_fixed_hosts_and_expected_methods() {
        let fixtures = valid_requests();
        assert_eq!(fixtures.len(), Op::ALL.len());
        for (operation, params, body, method, host, expected_path, has_body) in fixtures {
            let request = build(operation, params, body);
            assert_eq!(request.method, method, "{}", operation.as_str());
            assert!(
                request.url.starts_with(&format!("https://{host}/")),
                "{}",
                operation.as_str()
            );
            assert!(
                request.url.starts_with("https://www.googleapis.com/")
                    || request.url.starts_with("https://tasks.googleapis.com/")
            );
            let without_query = request.url.split('?').next().unwrap();
            assert!(
                without_query.ends_with(expected_path),
                "{}",
                operation.as_str()
            );
            assert_eq!(request.body.is_some(), has_body, "{}", operation.as_str());
        }
        assert_eq!(
            Op::try_from("tasks.tasks.reorder").unwrap(),
            Op::TaskReorder
        );
        assert_eq!(
            Op::ALL
                .iter()
                .map(|operation| operation.as_str())
                .collect::<std::collections::HashSet<_>>()
                .len(),
            20
        );
    }

    #[test]
    fn resource_ids_are_encoded_as_individual_segments_and_alias_stays_literal() {
        let event = build(
            Op::EventGet,
            json!({"calendarId":"c/%? @","eventId":"e/ü?"}),
            None,
        );
        assert!(
            event
                .url
                .contains("/calendars/c%2F%25%3F%20%40/events/e%2F%C3%BC%3F")
        );

        let list = build(Op::TaskListsList, json!({}), None);
        assert!(list.url.contains("/users/@me/lists"));

        let task = build(Op::TaskGet, json!({"tasklist":"@me","task":"x"}), None);
        assert!(task.url.contains("/lists/%40me/tasks/x"));
    }

    #[test]
    fn query_values_are_encoded_and_path_keys_are_not_repeated() {
        let request = build(
            Op::EventsList,
            json!({"calendarId":"c/%?","pageToken":"next &+/%?","singleEvents":true,"maxResults":250}),
            None,
        );
        assert!(request.url.contains("/calendars/c%2F%25%3F/events?"));
        assert!(request.url.contains("pageToken=next%20%26%2B%2F%25%3F"));
        assert!(request.url.contains("singleEvents=true"));
        assert!(request.url.contains("maxResults=250"));
        assert!(!request.url.contains("calendarId="));
    }

    #[test]
    fn task_move_and_reorder_are_bodyless_move_routes() {
        let movement = build(
            Op::TaskMove,
            json!({"tasklist":"source","task":"t","destinationTasklist":"destination"}),
            None,
        );
        assert_eq!(movement.method, HttpMethod::Post);
        assert!(
            movement
                .url
                .contains("/lists/source/tasks/t/move?destinationTasklist=destination")
        );
        assert!(movement.body.is_none());

        let reorder = build(
            Op::TaskReorder,
            json!({"tasklist":"l","task":"t","previous":"p","parent":"parent"}),
            None,
        );
        assert_eq!(reorder.method, HttpMethod::Post);
        assert!(
            reorder
                .url
                .contains("/lists/l/tasks/t/move?parent=parent&previous=p")
        );
        assert!(reorder.body.is_none());
    }

    #[test]
    fn body_shapes_match_the_allowed_google_fields() {
        let event = build(
            Op::EventPatch,
            json!({"calendarId":"c","eventId":"e"}),
            Some(
                json!({"start":{"dateTime":"2026-12-09T10:00:00Z","timeZone":"UTC"},"end":{"dateTime":"2026-12-09T11:00:00Z"},"summary":"Review"}),
            ),
        );
        assert!(event.body.is_some());

        let clear_due = build(
            Op::TaskPatch,
            json!({"tasklist":"l","task":"t"}),
            Some(json!({"due":null})),
        );
        assert_eq!(
            serde_json::from_slice::<Value>(clear_due.body.as_ref().unwrap()).unwrap(),
            json!({"due":null})
        );
    }

    #[test]
    fn rejects_unknown_operations_params_bodies_and_wrong_types() {
        assert_eq!(
            GoogleRequest::from_untrusted("tasks.tasks.clear", json!({}), None, None),
            Err(GoogleRequestError::UnsupportedOperation)
        );

        let invalid = [
            GoogleRequest::new(
                Op::TaskGet,
                json!({"tasklist":"l","task":"t","host":"evil"}),
                None,
            ),
            GoogleRequest::new(
                Op::EventsList,
                json!({"calendarId":"c","singleEvents":"true"}),
                None,
            ),
            GoogleRequest::new(Op::CalendarList, json!({"maxResults":1.0}), None),
            GoogleRequest::new(Op::CalendarList, json!({"maxResults":251}), None),
            GoogleRequest::authorized(
                Op::EventInsert,
                json!({"calendarId":"c","sendUpdates":"all"}),
                Some(json!({"summary":"x"})),
                Auth::UserSave,
            ),
            GoogleRequest::authorized(
                Op::TaskInsert,
                json!({"tasklist":"l"}),
                Some(json!({"title":"x","attendees":[]})),
                Auth::UserSave,
            ),
            GoogleRequest::authorized(
                Op::TaskPatch,
                json!({"tasklist":"l","task":"t"}),
                Some(json!({"status":"unknown"})),
                Auth::UserSave,
            ),
            GoogleRequest::authorized(
                Op::TaskMove,
                json!({"tasklist":"l","task":"t","destinationTasklist":"l"}),
                None,
                Auth::UserSave,
            ),
            GoogleRequest::authorized(
                Op::TaskReorder,
                json!({"tasklist":"l","task":"t","previous":"t"}),
                None,
                Auth::UserSave,
            ),
            GoogleRequest::authorized(
                Op::TaskReorder,
                json!({"tasklist":"l","task":"t","parent":""}),
                None,
                Auth::UserSave,
            ),
            GoogleRequest::authorized(
                Op::EventDelete,
                json!({"calendarId":"c","eventId":"e"}),
                Some(json!({})),
                Auth::ConfirmedDelete,
            ),
            GoogleRequest::new(
                Op::TaskGet,
                json!({"tasklist":"l","task":"t"}),
                Some(json!({"title":"unexpected"})),
            ),
        ];
        for request in invalid {
            assert!(
                GoogleRequestBuilder::build(&request).is_err(),
                "{}",
                request.operation().as_str()
            );
        }
    }

    #[test]
    fn rejects_missing_or_oversized_resource_ids_and_malformed_nested_times() {
        let missing = GoogleRequest::new(Op::CalendarGet, json!({}), None);
        assert!(matches!(
            GoogleRequestBuilder::build(&missing),
            Err(GoogleRequestError::InvalidInput("resource_identity"))
        ));

        let oversized_id = "x".repeat(4097);
        let oversized =
            GoogleRequest::new(Op::CalendarGet, json!({"calendarId":oversized_id}), None);
        assert!(GoogleRequestBuilder::build(&oversized).is_err());

        let malformed = GoogleRequest::new(
            Op::EventPatch,
            json!({"calendarId":"c","eventId":"e"}),
            Some(json!({"start":{"dateTime":123,"admin":"value"}})),
        );
        assert!(GoogleRequestBuilder::build(&malformed).is_err());
    }

    #[test]
    fn mutation_requests_require_the_matching_explicit_authorization() {
        let unauthorized_delete =
            GoogleRequest::new(Op::TaskDelete, json!({"tasklist":"l","task":"t"}), None);
        assert!(GoogleRequestBuilder::build(&unauthorized_delete).is_err());

        let unsafe_task_edit = GoogleRequest::authorized(
            Op::TaskDelete,
            json!({"tasklist":"l","task":"t"}),
            None,
            Auth::UserSave,
        );
        assert!(GoogleRequestBuilder::build(&unsafe_task_edit).is_err());

        let cancelled_write = GoogleRequest::authorized(
            Op::TaskDelete,
            json!({"tasklist":"l","task":"t"}),
            None,
            Auth::Cancelled,
        );
        assert!(GoogleRequestBuilder::build(&cancelled_write).is_err());

        let completion_toggle = GoogleRequest::authorized(
            Op::TaskPatch,
            json!({"tasklist":"l","task":"t"}),
            Some(json!({"status":"completed"})),
            Auth::UserCompletionToggle,
        );
        assert!(GoogleRequestBuilder::build(&completion_toggle).is_ok());

        let broad_edit_disguised_as_toggle = GoogleRequest::authorized(
            Op::TaskPatch,
            json!({"tasklist":"l","task":"t"}),
            Some(json!({"title":"changed","status":"completed"})),
            Auth::UserCompletionToggle,
        );
        assert!(GoogleRequestBuilder::build(&broad_edit_disguised_as_toggle).is_err());
    }
}
