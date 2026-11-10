# MAS Worker SPIFFE Proxy

## Goal

Route MAS worker A2A calls through Praxis with a fresh SPIFFE JWT-SVID, without changing MAS source code. Keep the integration optional until MAS has native workload identity and delegation-session support.

## Optional Worker Integration

Set `mas.enableSpiffe: true` in the Helm values to add a SPIFFE-enabled proxy sidecar to the MAS worker pod. The sidecar uses the pod's Workload API socket, replaces the MAS A2A `Authorization` header with a fresh JWT-SVID for `praxis-workflow-delegation`, and forwards A2A requests to the Praxis egress service.

The chart also adds an internal `mas-a2a-proxy` Service. Configure the MAS A2A node to use one of these endpoints:

- `http://<release>-mas-a2a-proxy.<namespace>.svc:8090/agent-a`
- `http://<release>-mas-a2a-proxy.<namespace>.svc:8090/agent-b`

The proxy serves an Agent Card for each endpoint and rewrites its advertised interfaces to the proxy Service. It permits only the configured Agent A and Agent B paths. The chart restricts Service ingress to MAS API and worker pods.

The default is `mas.enableSpiffe: false`. In that mode, the chart does not add the worker proxy, its Workload API socket mount, the Service, or its NetworkPolicy. Do not configure MAS to send A2A calls through the Praxis egress listener while this option is disabled.

## Praxis Authentication and MAS API

Praxis's `workflow` egress chain always requires a valid JWT-SVID. The `mas.enableSpiffe` option does not disable or relax that check. When the option is enabled, the sidecar supplies the required worker identity. When it is disabled, Praxis continues to reject requests that lack a valid SVID.

The MAS API remains behind the existing Praxis `mas-ingress` listener. Console and MAS API OAuth behavior remains unchanged. This integration does not add SPIFFE authentication to the MAS API.

## Current Limitation

This proxy demonstrates worker identity authentication only. It strips incoming authorization and workflow-context headers before forwarding the request. MAS does not provide trusted delegation-session context to the proxy, so Praxis can authenticate the SVID and then deny an A2A request because its delegation session is missing. Record that result separately from an SVID authentication failure.

The integration does not add Praxis INITIATE, ACQUIRE, or REVOKE calls to MAS. It does not change the Praxis delegation filter, target-agent authorization, Token Exchange, refresh, or session lifecycle. Do not treat an accepted SVID as authorization to invoke an agent.

Revision 15 used a direct CSI socket mount in the MAS worker container. Revision 16 replaces it with the optional sidecar mount described above.

## Validation Results

The following checks passed:

- `cargo check --locked --offline --manifest-path demo/app/Cargo.toml` and `cargo +nightly fmt --check --manifest-path demo/app/Cargo.toml` passed.
- `helm lint` passed. Helm rendering with `mas.enableSpiffe: false` omitted the proxy resources and Workload API volume. Rendering with `mas.enableSpiffe: true` included the sidecar, Service, NetworkPolicy, and volume.
- The A2A image was built and pushed with the Makefile's default commit tag, `c013ccd5da26176bd52c6dbb36dc9485a21bfac3`.
- Helm release `workflow` was upgraded to revision 16 on cn-ai-lab with `mas.enableSpiffe: true`. Worker pod `workflow-mas-worker-574bb7d5b7-dzqb5` reached `2/2 Running`; the proxy container saw the Workload API socket.
- Agent Card discovery through the proxy returned HTTP 200 and advertised both interfaces through the internal proxy Service.
- A POST through the proxy with a forged bearer and forged delegation-session header returned HTTP 400. Proxy and Praxis logs shared request ID `5e90ef77-c592-4516-88de-06032560d535`. Praxis returns 401 when SVID authentication fails; its request filter authenticates the SVID before it checks delegation context. The 400 therefore confirms SVID authentication passed, then Praxis rejected the missing workflow or session context.
- A direct request to Praxis with a forged bearer returned HTTP 401.
- A MAS workflow run called the public Praxis Route directly at `/agent-a/` and received HTTP 401. Praxis logged request ID `5fd46c51833bf51d2bfe000000000001`; the worker proxy had no corresponding request. This confirms that the MAS A2A node was not configured to use the optional proxy.

The A2A POST was a proxy probe from the MAS API pod. It was not a workflow submitted through MAS.

## Remaining Work

Update the MAS A2A node's Agent A URL to `http://workflow-mas-a2a-proxy.workflow-delegation.svc:8090/agent-a/`. Use the corresponding `/agent-b/` URL for Agent B. Then rerun the workflow and correlate its A2A request with the proxy and Praxis logs. The proxy sends a fresh SVID, but the current integration still lacks delegation-session and workflow context, so Praxis is expected to reject the request after SVID authentication. Completing INITIATE, ACQUIRE, and REVOKE remains outside this step. Never log or persist a raw token or SVID.

Use **cn-ai-lab** for MAS, Praxis, SPIRE, and agent operations. Do not use ai-dev03.
