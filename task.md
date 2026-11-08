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

The previous task notes recorded a worker socket mount on cn-ai-lab, but they do not establish the state of the current release. The optional sidecar must be built and deployed with `mas.enableSpiffe: true` before live validation.

## Validation

Use **cn-ai-lab** for MAS, Praxis, SPIRE, and agent operations. Do not use ai-dev03.

Validate the chart with the option both disabled and enabled. Then deploy the enabled configuration, verify that the proxy receives a SVID from the mounted socket, and submit a real MAS workflow through the existing Console or API path. Correlate the proxy's `x-request-id` with the Praxis access log. Record whether Praxis rejects the SVID or accepts it and denies the request for missing delegation-session context. Never log or persist a raw token or SVID.
