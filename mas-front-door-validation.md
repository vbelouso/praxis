# MAS Front Door Validation

Date: 8 November 2026. Helm release: `workflow`, namespace `workflow-delegation`. API acceptance runs against revision 11; Console SSO configuration deploys as revision 12.

**Result:** The MAS API acceptance test passes through Praxis and directly through the MAS Service with RHBK test credentials. Revision 12 configures the MAS API for the existing Console staging SSO flow. Subsequent server logs confirm successful authentication of the user's account and HTTP 200 responses for Console resource, catalog, and settings requests.

## Existing Routing

The user confirms that Console uses this service URL:

```text
https://workflow-mas-workflow-delegation.apps.cn-ai-lab.2vn8.p1.openshiftapps.com/api
```

The existing `workflow-mas` Route targets `workflow-praxis:mas` on port 8081. The `mas-ingress` listener uses only a router and load balancer, forwarding to `workflow-mas-api.workflow-delegation.svc:8081`. The separate port 8080 chain retains the Workflow Delegation filter. Revision 12 changes the MAS API authentication configuration. Routing, application code, Temporal, workers, and the delegation implementation remain unchanged.

## Acceptance Fixture Correction

The original test blueprint references `mock_agent_node`. The deployed MAS catalog does not register this type. Both direct and proxied submissions return the same HTTP 500 error:

```text
'No spec registered for ResourceCategory.NODE/mock_agent_node'
```

The correction removes that node from `charts/workflow-delegation/files/mas-frontdoor-test.py`. The blueprint now connects the deployed `user_question_node` and `final_answer_node` types. This fixture exercises Temporal execution without external agents or language models; it does not validate a generated assistant answer.

Initially, only the test ConfigMap, `workflow-mas-test`, receives the corrected script. The API and Praxis deployments do not restart for that correction. The subsequent SSO change restarts only the MAS API. Existing unrelated working-tree changes remain intact.

## Validation Results

The final command succeeds, with test phase `Succeeded` from 15:42:58 to 15:43:16 UTC:

```bash
helm test workflow -n workflow-delegation --filter name=workflow-mas --timeout 10m
oc logs job/workflow-mas -n workflow-delegation --tail=10
helm lint charts/workflow-delegation -f /tmp/mas-frontdoor-values.yaml
```

Helm lint passes. The Job reports:

```text
MAS front-door acceptance passed: auth errors match, direct and Praxis sessions returned HTTP 202 and completed in Temporal, and both NDJSON streams forwarded a heartbeat and workflow events.
```

The test compares an internal direct Service URL with the public HTTPS Praxis URL. The same initiating Bearer token authenticates both paths; no credentials are printed or saved.

| Operation | Direct MAS | Through Praxis |
| --- | --- | --- |
| Missing-token request | HTTP 401 | HTTP 401; matching JSON body |
| Session creation | HTTP 200 | HTTP 200 |
| Submission | HTTP 202; workflow ID | HTTP 202; workflow ID |
| Status retrieval | HTTP 200; `COMPLETED` | HTTP 200; `COMPLETED` |
| State retrieval | HTTP 200 | HTTP 200; matching top-level keys |
| Event subscription | HTTP 200, NDJSON | HTTP 200, NDJSON |
| Stream buffering header | `X-Accel-Buffering: no` | Preserved |
| Heartbeats and application events | Received | Received |

An initial invocation with `--logs` reports test success but exits with a log retrieval error, `pods "workflow-mas" not found`. Running without `--logs` succeeds; `oc logs job/workflow-mas` retrieves the successful test output.

## Console Authentication Failure

At the timestamp supplied by the user, 15:39:45 UTC, MAS logs `auth.failed` with `Signature verification failed`. A token reaches the validator, but the configured realm key cannot verify its signature. The `userId=anonymous` query parameter alone does not establish the authenticated identity.

Revision 11 uses `IDENTITY_PROVIDER_MODE=prod`, the PoC RHBK `workflow-delegation` realm as `SSO_ISSUER_URI`, and `workflow-delegation` as `SSO_AUDIENCE`. The successful API test uses a fresh token from that configured RHBK realm.

The user decodes the private Console token locally and shares only the issuer and audiences. The issuer is `https://sso.stage.redhat.com/auth/realms/redhat-external`. Its audiences include `cloud-services`, `api.graphql`, `api.ask_red_hat`, `api.console`, and `api.iam`. The token itself is not requested, read, printed, or saved by the agent.

The inspected upstream MAS API Helm values already use that staging SSO issuer and an empty `identity.ssoAudience`. Revision 12 restores those API settings through a new `mas.identity.issuerUri` override. An empty audience with this override follows upstream MAS behavior: the existing validator checks the signature, issuer, and lifetime without a fixed audience check. No audience is selected solely because it occurs in the supplied claim list.

The default chart profile retains its RHBK issuer and requester audience for automated acceptance. With an external API issuer, the RHBK-based MAS acceptance Job is omitted because its test token belongs to another issuer. The Workflow Delegation acceptance Job remains registered. Console verification uses the user's existing private login token.

Before switching issuers, the existing authenticated MAS settings API adds the user-supplied `vbelouso@redhat.com` entry to the persisted admin list, preserving existing entries. MAS matches that list against the token username or user ID. Subsequent `auth.success` records identify the authenticated username as `vbelouso@redhat.com`, confirming that the supplied entry matches.

The rollout command succeeds:

```bash
helm upgrade workflow charts/workflow-delegation -n workflow-delegation \
-f /tmp/mas-console-values.json --no-hooks --wait --timeout 10m
```

Before rollout, rendered-resource comparison confirms that only the MAS API issuer and audience environment values change, alongside the corrected test ConfigMap. The worker, Praxis, Orchestrator, agents, and RHBK deployments do not change. The API retains the same image digest after rollout. Both the Console and RHBK fixture profiles pass Helm lint.

The new API pod can retrieve the staging realm's public signing key over verified HTTPS. The MAS health endpoint returns HTTP 200 through Praxis. Logs from the new API pod then record 37 successful authentications for `vbelouso@redhat.com`, with no authentication failures or admin denials in that observation window.

Console traffic after rollout includes the following results. Counts describe one observation window and can increase with subsequent browser activity.

| Console request | Status | Observed count |
| --- | --- | --- |
| GET `/api/resources/resources.list` | HTTP 200 | 24 |
| GET `/api/catalog/elements.list.get` | HTTP 200 | 6 |
| GET `/api/settings/settings.get` | HTTP 200 | 1 |
| OPTIONS for these endpoints | HTTP 200 | 15 |

The server evidence confirms authentication, admin access, and API connectivity for the existing Console flow through Praxis. Browser rendering is not directly inspected. The agent does not read the user's token or the local file that might contain it.

## Images and Practical Limits

The deployed images resolve to these digests:

| Component | Image digest |
| --- | --- |
| Praxis | `quay.io/vbelouso/praxis-workflow-delegation@sha256:98905a034c6736f2eccb900134c798d12ab42fbbd62c5bd907cc11d8dc618d49` |
| MAS API and worker | `quay.io/redhat-services-prod/mas-tenant/mas-api@sha256:9c628fa3cb0d857e8c6e0541f83f9f90fcd9a01bd689b73c8807687dc710d85b` |

Earlier missing-token probes, 12 requests per path, measure median latency of 442.36 ms direct and 480.40 ms through the public Route. The 38.04 ms difference includes differing network and TLS paths: direct access uses a local port-forward. This comparison does not isolate Praxis processing time.

The Route timeout is 900 seconds; Praxis has a 30-second per-read upstream timeout. The inspected MAS Redis reader emits heartbeats after five-second idle reads. The short acceptance run verifies heartbeats and events, but does not validate prolonged streams, forced backend failures, or timeout recovery. Arbitrary header equivalence, browser rendering, real autonomous agents, and external integration workflows remain untested. Console preflights and authenticated API reads return HTTP 200 after the issuer correction.

Ingress and egress share the Praxis process and its availability. No additional delegation filter or session store is configured on ingress. The existing delegation lifecycle is not integrated into MAS.

Praxis is viable for the tested MAS API execution and streaming path. The Console issuer configuration is deployed, and server logs confirm successful Console authentication and identity-specific admin access through the same public URL.
