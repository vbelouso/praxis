# Workflow Delegation Demo

The demo exercises INITIATE, renewable authorization after the initiating access token expires, downstream credential injection, and REVOKE. ACME workloads provide the caller, Orchestrator, and two downstream Agents.

The [ACME workload image](app/README.md) is separate from the [Praxis runtime image](../integration/README.md#building-a-container-image). The [OpenShift demo guide](openshift/README.md) describes installation and live acceptance tools. The [Helm chart](../charts/workflow-delegation/README.md) owns deployment values and prerequisite installation.

For local Praxis execution with existing identity services and downstream workloads, use the [local integration guide](../integration/README.md).
