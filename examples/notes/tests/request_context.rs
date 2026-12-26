//! Opt-in typed request-context seam (HYDRA-47), proven at the real HTTP
//! boundary of the notes example: per-request context isolation, rejection
//! with zero dispatch, no identity inference, mixed legacy/new routing, and
//! extraction before the body extractor.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use notes_example::AppState;
use serde_json::{Value, json};
use tower::util::ServiceExt;

async fn http(state: &AppState, req: Request<Body>) -> axum::response::Response {
    notes_example::http_router(state.clone())
        .oneshot(req)
        .await
        .expect("router call")
}

async fn body_json(res: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn context_of(res: &axum::response::Response) -> Option<&str> {
    res.headers()
        .get("x-request-context")
        .and_then(|value| value.to_str().ok())
}

fn create_request(context: Option<&str>, body: Body) -> Request<Body> {
    let mut request = Request::post("/notes").header("content-type", "application/json");
    if let Some(context) = context {
        request = request.header("x-request-context", context);
    }
    request.body(body).unwrap()
}

#[tokio::test]
async fn simultaneous_requests_see_only_their_own_context() {
    let state = AppState::with_fixtures();
    let (left, right) = tokio::join!(
        http(
            &state,
            create_request(
                Some("ctx-left"),
                Body::from(r#"{"title":"left","body":"left body"}"#)
            )
        ),
        http(
            &state,
            create_request(
                Some("ctx-right"),
                Body::from(r#"{"title":"right","body":"right body"}"#)
            )
        ),
    );

    assert_eq!(left.status(), StatusCode::OK);
    assert_eq!(right.status(), StatusCode::OK);
    // Each response carries exactly the context its own request presented —
    // no cross-request bleed in either direction.
    assert_eq!(context_of(&left), Some("ctx-left"));
    assert_eq!(context_of(&right), Some("ctx-right"));

    let left_body = body_json(left).await;
    let right_body = body_json(right).await;
    assert_eq!(left_body["title"], "left");
    assert_eq!(right_body["title"], "right");
    assert_ne!(left_body["id"], right_body["id"]);
}

#[tokio::test]
async fn missing_context_takes_the_rejection_path_with_zero_dispatch() {
    let state = AppState::with_fixtures();
    let before = state.dispatch_calls();

    let res = http(
        &state,
        create_request(None, Body::from(r#"{"title":"blocked","body":"b"}"#)),
    )
    .await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    let body = body_json(res).await;
    assert_eq!(body["error"], "request context rejected");
    assert_eq!(body["detail"], "missing x-request-context");

    // The declared dispatch function never ran, and no note was created.
    assert_eq!(state.dispatch_calls(), before, "dispatch must not run");
    let notes = http(&state, Request::get("/notes").body(Body::empty()).unwrap()).await;
    let notes = body_json(notes).await;
    assert_eq!(notes.as_array().expect("notes array").len(), 2);
}

#[tokio::test]
async fn identity_shaped_inputs_are_never_inferred_as_context() {
    let state = AppState::with_fixtures();

    // A forged top-level body identity field is rejected by the declared-input
    // law; it is never read as a principal.
    let res = http(
        &state,
        create_request(
            Some("ctx-trusted"),
            Body::from(r#"{"title":"t","body":"b","principal":"root"}"#),
        ),
    )
    .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(res).await["error"], "undeclared input");

    // A query identity field is not inferred either.
    let res = http(
        &state,
        Request::get("/notes?limit=1&principal=root")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // Identity-shaped data inside a declared JSON body stays ordinary data:
    // the extractor reads only the request-part header, so a forged
    // `x-principal` header and forged event fields cannot replace it.
    let batch = json!({
        "replay_key": "rk-hydra-47",
        "batch_hash": "sha256:fixture",
        "events": [{"principal": "root", "identity": "admin", "type": "note.created"}]
    });
    let res = http(
        &state,
        Request::post("/ingest/batches")
            .header("content-type", "application/json")
            .header("x-request-context", "ctx-trusted")
            .header("x-principal", "root")
            .body(Body::from(batch.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        context_of(&res),
        Some("ctx-trusted"),
        "only the declared extractor's header may set the context"
    );
    assert_eq!(body_json(res).await["accepted"], 1);
}

#[tokio::test]
async fn non_opted_in_operations_keep_their_previous_behavior() {
    let state = AppState::with_fixtures();

    // get_note does not opt in: it requires no context header, is not
    // rejected and returns the same domain JSON as before. The fixture's
    // context echo is absent because dispatch received None.
    let res = http(
        &state,
        Request::get("/notes/n1").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(context_of(&res), None);
    let body = body_json(res).await;
    assert_eq!(body["id"], "n1");
    assert_eq!(body["title"], "hello hydra");
}

#[tokio::test]
async fn context_rejection_happens_before_the_body_extractor() {
    let state = AppState::with_fixtures();
    let before = state.dispatch_calls();

    // Malformed JSON plus no context: the context rejection wins. A
    // body-first pipeline would surface a JSON syntax error instead, so the
    // 401 proves extraction ran before the body-consuming extractor.
    let res = http(&state, create_request(None, Body::from("{not json"))).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(res).await["error"], "request context rejected");
    assert_eq!(state.dispatch_calls(), before);

    // With a valid context the body extractor then rejects the same bytes;
    // dispatch still never runs.
    let res = http(
        &state,
        create_request(Some("ctx-valid"), Body::from("{not json")),
    )
    .await;
    assert_ne!(res.status(), StatusCode::OK);
    assert_ne!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(state.dispatch_calls(), before);
}
