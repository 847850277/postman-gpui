//! Short authoring examples. Keep syntax in sync with the shared Flow schemas
//! and compile the snippets in tests, including the legacy HTTP forms.
use super::*;
use serde_json::json;

struct Topic {
    key: &'static str,
    summary: &'static str,
    required_fields: &'static [&'static str],
    example: Value,
    common_mistakes: &'static [&'static str],
    related: &'static [&'static str],
}

impl Topic {
    fn summary(&self) -> TopicSummary {
        TopicSummary {
            key: self.key,
            summary: self.summary,
        }
    }

    fn conditional_fields(&self, version: u64) -> BTreeMap<&'static str, &'static str> {
        match self.key {
            "api_bindings" => BTreeMap::from([(
                if version == 1 {
                    "request.bindings"
                } else {
                    "bindings"
                },
                "Required when the API declares parameters. Bind each parameter exactly once.",
            )]),
            "sql_parameters" => BTreeMap::from([(
                "params",
                "Required when SQL contains placeholders. Bind each named or positional parameter.",
            )]),
            _ => BTreeMap::new(),
        }
    }
}

// Keep the profile and dialect together. Only use metadata visible through
// get_capabilities, including when a static catalog narrows an execution policy.
fn adapt_sql_example(server: &FlowMcpServer, example: &mut Value) -> Option<&'static str> {
    example.get("datasource")?;
    let DatasourceCapabilities::Restricted { profiles, .. } =
        policy::datasource_capabilities(&server.options, server.policy.as_deref())
    else {
        return None;
    };
    let Some((name, profile)) = profiles.into_iter().next() else {
        return Some(
            "No datasource is visible. Replace the placeholders db and sqlite with a configured profile and its dialect before validating.",
        );
    };
    example["datasource"] = Value::String(name);
    example["dialect"] = json!(profile.dialect);
    None
}

pub(super) fn lookup(
    server: &FlowMcpServer,
    args: DslHelpArguments,
) -> Result<DslHelpOutput, String> {
    let version = args.scope.schema_version.unwrap_or(2);
    let domains = server.selected_domains(&args.scope)?;
    let available = topics(version, domains);
    let mut result = DslHelpOutput {
        schema_version: version,
        domains: policy::names(domains),
        topics: Vec::new(),
        topic: None,
    };
    let Some(key) = args.topic else {
        result.topics = available.iter().map(Topic::summary).collect();
        return Ok(result);
    };
    let Some(topic) = available.iter().find(|t| t.key == key) else {
        let keys: Vec<_> = available.iter().map(|t| t.key).collect();
        return Err(format!(
            "Unknown or unavailable topic. Available topics: {}",
            keys.join(", ")
        ));
    };
    let mut example = topic.example.clone();
    result.topic = Some(TopicHelp {
        info: topic.summary(),
        required_fields: topic.required_fields,
        conditional_fields: topic.conditional_fields(version),
        example_note: adapt_sql_example(server, &mut example),
        example,
        common_mistakes: topic.common_mistakes,
        related_topics: topic
            .related
            .iter()
            .copied()
            .filter(|key| available.iter().any(|t| t.key == *key))
            .collect(),
        example_ids: examples::for_topic(server, version, domains, topic.key)?,
    });
    Ok(result)
}

fn topics(version: u64, domains: DomainSet) -> Vec<Topic> {
    let producer = if version == 1 {
        json!({"step":"read","name":"value"})
    } else {
        json!({"step":"state","name":"has_failure"})
    };
    let mut topics = vec![
        Topic {
            key: "references",
            summary: if version == 1 {
                "Use input for a declared input or output with step and name for a visible export."
            } else {
                "Use input for a declared input or output for a visible export. A step reference accepts step and name, or step and output."
            },
            required_fields: &["output.step", "output.name"],
            example: json!({"output":producer}),
            common_mistakes: &["Using a display name or a later step's output.", "Reading a child step outside its loop."],
            related: &["scope", "loop_exports", "sql_parameters"],
        },
        Topic {
            key: "scope",
            summary: "A flow input is visible to its steps. Loop bindings stay inside the body. A later step can read an earlier visible export.",
            required_fields: &["input"],
            example: json!({"input":"customer"}),
            common_mistakes: &["Referencing a loop local from a sibling step.", "Assuming a skipped step produced a value."],
            related: &["references","api_bindings","loop_exports","map","filter"],
        },
        Topic {
            key: "calc",
            summary: if version == 1 {
                "Use calc in a text or JSON expression. Legacy calculations use floating point and accept numeric strings."
            } else {
                "Use calc in a value expression. Arithmetic uses Decimal and accepts Int or Decimal operands."
            },
            required_fields: &["calc"],
            example: json!({"calc":"floor(9 / 2)"}),
            common_mistakes: &["Using an unavailable operand or dividing by zero.", "Leaving unusual identifiers unquoted instead of enclosing them in backticks."],
            related: &["references","scope"],
        },
        Topic {
            key: "loop_exports",
            summary: if version == 1 {
                "In for_each.exports, collect a child output by step and name. Read the collection through the loop ID. Bound the loop with max_iterations."
            } else {
                "In for_each.exports, collect a child output by step and either name or output. Read the collection through the loop ID. Bound the loop with max_iterations."
            },
            required_fields: &["name","collect.step","collect.name"],
            example: json!({"name":"values","collect":producer}),
            common_mistakes: &["Referencing the child directly after the loop.", "Expecting one result per iteration when the producing step can be skipped."],
            related: &["scope","references","iteration_outcome"],
        },
        Topic {
            key: "includes",
            summary: "Use includes at the document root or include at a step position. Resolve all paths from the same workspace root. A prefix lets you reuse steps.",
            required_fields: &["include"],
            example: json!({"include":"steps.yml","prefix":"again"}),
            common_mistakes: &["Resolving nested paths relative to the importing file.", "Saving flattened YAML over the original entry."],
            related: &["scope","references"],
        },
    ];
    if version == 2 {
        topics.extend([
            Topic {
                key: "get",
                summary: "Read a JSON value along a static path of exact keys and zero-based array indices. A default handles missing keys and out-of-range indices.",
                required_fields: &["value","path"],
                example: json!({"get":{"value":{"literal":{"items":[42]}},"path":["items",0]}}),
                common_mistakes: &["Using a string for an array index.", "Expecting default to replace a present null or a type error."],
                related: &["merge","map","filter","references"],
            },
            Topic {
                key: "merge",
                summary: "Merge an array of object expressions from left to right. Later keys replace earlier keys. Merge nested objects explicitly.",
                required_fields: &["merge"],
                example: json!({"merge":[{"literal":{"count":1}},{"literal":{"count":2}}]}),
                common_mistakes: &["Expecting a deep merge or array concatenation.", "Using null to delete a key."],
                related: &["get","map"],
            },
            Topic {
                key: "map",
                summary: "Transform each item in order. Evaluate items in the outer scope. Only value sees the item named by as and the optional zero-based index named by index_as. Set max_items to a positive integer. Longer inputs fail.",
                required_fields: &["items","as","max_items","value"],
                example: json!({"map":{"items":{"literal":[1,2]},"as":"n","max_items":2,"value":{"input":"n"}}}),
                common_mistakes: &["Reusing a local outside value.", "Giving as and index_as the same name.", "Expecting excess items to be truncated."],
                related: &["filter","get","scope","merge"],
            },
            Topic {
                key: "filter",
                summary: "Keep matching items in order. Evaluate items in the outer scope. Only where sees the item named by as. Set max_items to a positive integer. Longer inputs fail before filtering.",
                required_fields: &["items","as","max_items","where"],
                example: json!({"filter":{"items":{"literal":[1,2]},"as":"n","max_items":2,"where":{"eq":[{"input":"n"},{"literal":2}]}}}),
                common_mistakes: &["Using index_as, which only map supports.", "Using the local binding outside where.", "Expecting max_items to truncate the result."],
                related: &["map","get","scope"],
            },
            Topic {
                key: "iteration_outcome",
                summary: "Use an iteration_outcome step to inspect prior failures in the current iteration under on_error: continue.",
                required_fields: &["id","kind"],
                example: json!({"id":"state","kind":"iteration_outcome"}),
                common_mistakes: &["Assuming failed_step is set before any failure.", "Treating the latest failure as the entire failures array."],
                related: &["loop_exports","references"],
            },
        ]);
    }
    if domains.http {
        topics.push(Topic {
            key: "api_bindings",
            summary: "If the API declares parameters, supply bindings in the caller's scope. The API request sees its own parameters and built-ins.",
            required_fields: if version == 1 { &["id","request.kind","request.api"] } else { &["id","kind","api"] },
            example: if version == 1 {
                json!({"id":"call","request":{"kind":"api","api":"lookup","bindings":{"key":{"input":"customer"}}}})
            } else {
                json!({"id":"call","kind":"http","api":"lookup","bindings":{"key":{"input":"customer"}}})
            },
            common_mistakes: &["Reading flow inputs directly inside an API.", "Omitting a declared parameter or adding an unknown binding."],
            related: &["scope","references","assertions"],
        });
    }
    if domains.http || domains.sql {
        topics.push(if domains.sql {
            Topic {
                key: "assertions",
                summary: if domains.http {
                    "Use checks for HTTP status or JSONPath. For SQL, add assertions to the step to compare a projection with an expected expression."
                } else {
                    "Add assertions to a SQL step to compare a projection with an expected expression."
                },
                required_fields: &["actual","predicate","expected"],
                example: json!({"actual":{"kind":"row_count"},"predicate":"eq","expected":{"literal":1}}),
                common_mistakes: &[
                    "Comparing affected_rows when you need row_count.",
                    "Confusing missing rows and columns in a cell projection. An out-of-range row returns null. A missing column raises SqlProjection.",
                ],
                related: &["sql_parameters","transactions","api_bindings"],
            }
        } else {
            Topic {
                key: "assertions",
                summary: "Add checks to the calling HTTP step to verify the response status or JSONPath values.",
                required_fields: &["kind","equals"],
                example: json!({"kind":"status","equals":200}),
                common_mistakes: &["Putting checks inside the request.", "Using a string for the expected status code."],
                related: &["api_bindings","references"],
            }
        });
    }
    if domains.sql {
        topics.extend([
            Topic {
                key: "sql_parameters",
                summary: "Bind each named placeholder in params or use an ordered array for positional placeholders. Bind codes such as 00123 as strings to keep leading zeros.",
                required_fields: &["id","kind","datasource","dialect","sql"],
                example: json!({"id":"read","kind":"sql","datasource":"db","dialect":"sqlite","sql":"SELECT :code","params":{"code":{"literal":"00123"}}}),
                common_mistakes: &["Interpolating values into SQL.", "Mixing named and positional bindings or including the colon in a binding key."],
                related: &["transactions","assertions","references"],
            },
            Topic {
                key: "transactions",
                summary: "Begin a named sql_transaction, enlist SQL steps using transaction, then commit or roll back the same name on the same profile.",
                required_fields: &["id","kind","datasource","dialect","transaction","action"],
                example: json!({"id":"start","kind":"sql_transaction","datasource":"db","dialect":"sqlite","action":"begin","transaction":"tx"}),
                common_mistakes: &["Omitting write mode on begin or any enlisted step in a write transaction.", "Using write mode on commit or rollback."],
                related: &["sql_parameters","assertions"],
            },
        ]);
    }
    topics
}
