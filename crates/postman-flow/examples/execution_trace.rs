//! Run with `cargo run -p postman-flow --example execution_trace`.
//! No network or database required.
use futures::StreamExt;
use postman_flow::multi::{
    self, ExecutionTrace, ExecutionTraceBuilder, TraceExporter, TraceSink, TraceUpdate,
};
use std::convert::Infallible;

#[derive(Default)]
struct Recording {
    updates: usize,
    json: Vec<u8>,
}

impl TraceSink for Recording {
    type Error = Infallible;

    fn on_update(&mut self, _: &TraceUpdate<'_>) -> Result<(), Self::Error> {
        self.updates += 1;
        Ok(())
    }
}

impl TraceExporter for Recording {
    type Error = serde_json::Error;

    fn export(&mut self, trace: &ExecutionTrace) -> Result<(), Self::Error> {
        self.json = serde_json::to_vec(trace)?;
        Ok(())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let plan = multi::compile_flow(
        "schema_version: 2\nflow: {name: example, steps: [{id: state, kind: iteration_outcome}]}",
        &Default::default(),
    )?;
    let mut builder = ExecutionTraceBuilder::new(&plan, Default::default());
    let mut recording = Recording::default();
    let mut run = multi::execute_document(
        plan.clone(),
        #[cfg(feature = "http")]
        NoHttp,
        Default::default(),
    )?;
    assert!(builder.attach(&run));
    futures::executor::block_on(async {
        while let Some(item) = run.next().await {
            for update in builder.observe_updates(&item, Some(&run)) {
                recording.on_update(&update).unwrap();
            }
        }
    });
    drop(run);
    let trace = builder.finish();
    recording.export(&trace)?;
    println!(
        "{} updates, {} bytes",
        recording.updates,
        recording.json.len()
    );
    Ok(())
}

#[cfg(feature = "http")]
struct NoHttp;

#[cfg(feature = "http")]
impl postman_http::HttpTransport for NoHttp {
    async fn execute(
        &self,
        _: postman_http::request::Request,
        _: postman_http::request::RequestOptions,
    ) -> Result<postman_http::HttpResponse, postman_http::HttpError> {
        unreachable!("this example uses kernel steps only")
    }
}
