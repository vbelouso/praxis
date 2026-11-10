# Workflow Delegation Demo

MAS is the sole workflow orchestrator. The demo deploys MAS API and Worker workloads, Agent A, Agent B, and an ACME-to-MAS acceptance caller. The current MAS baseline does not implement the Praxis delegation lifecycle, and the chart uses a mutable MAS image. The ACME caller sends the proposed subject-token header, but the MAS baseline ignores it. The acceptance flow checks the configured MAS workflow; it does not verify Praxis INITIATE, ACQUIRE, target claims, renewal, or REVOKE. Refer to the [implementation plan](../docs/IMPLEMENTATION.md) for the remaining MAS implementation, image, live-token, and external Console caller gates.

The [ACME workload image](app/README.md) is separate from the [Praxis runtime image](../integration/README.md#building-a-container-image). The [OpenShift demo guide](openshift/README.md) describes installation and live acceptance tools. The [Helm chart](../charts/workflow-delegation/README.md) owns deployment values and prerequisite installation.

For local Praxis execution with existing identity services and downstream workloads, use the [local integration guide](../integration/README.md).
