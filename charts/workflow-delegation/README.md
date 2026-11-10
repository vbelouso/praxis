# Workflow Delegation Helm Chart

The chart installs the OpenShift workflow delegation demo with one Helm command. It discovers existing RHBK and SPIFFE services, provisions missing dependencies, and waits for them before deploying Praxis, MAS as the workflow orchestrator, both Agents, and the ACME-to-MAS acceptance caller. There is no separate Rust Orchestrator deployment.

The chart pins MAS to the reviewed baseline image digest. That baseline does not implement the proposed Praxis delegation lifecycle or the `X-Delegation-Subject-Token` submit header. This Praxis repository does not change MAS source code. Praxis integrates through public MAS HTTP and A2A interfaces; it does not query or connect to Temporal.

Praxis uses restart-destructive in-memory delegation stores in this demo. The optional integration adapter also keeps run records in one process. A newly provisioned RHBK instance and PostgreSQL database each use one replica. These settings do not provide production high availability.

## Requirements

Use Helm 3 or Helm 4 and an authenticated OpenShift context. The installing account must be able to discover cluster resources and create the setup hook's temporary ClusterRole and ClusterRoleBinding. The hook provisions Operators through OpenShift Lifecycle Manager (OLM).

Publish the [Praxis runtime image](../../integration/README.md#building-a-container-image) and [ACME workload image](../../demo/app/README.md) before installation. Use `make publish-images` to build and push both images, or publish each image separately. Run `make --no-print-directory image-refs` with the same overrides to print their references for Helm. Both image tags default to the full repository commit SHA. The chart deploys published images and does not compile them.

The identity Operator resources follow [Installing the Zero Trust Workload Identity Manager using the CLI](https://docs.redhat.com/en/documentation/openshift_container_platform/4.21/html/security_and_compliance/zero-trust-workload-identity-manager#zero-trust-manager-install-cli_zero-trust-manager-install). The chart uses its documented OLM package, channel, CR kinds, and Workload API socket settings.

The setup image must provide `oc`, Bash, and standard shell utilities. Its default is the Red Hat OpenShift CLI image. Pulling Red Hat images requires the applicable registry access. For private images, create a pull Secret in the release namespace and reference it through `imagePullSecrets`.

HTTPS certificates for RHBK, SPIFFE discovery, Praxis, and the MAS front door must be trusted by the workload images. The chart does not disable certificate validation.

## Install the Demo

Copy [values.example.yaml](values.example.yaml) outside the repository. Set `images.praxis` and `images.app` to the published image references, replacing `<praxis-commit-sha>` and `<app-commit-sha>` with the published source commit tag for each image. These tags can differ. The current checkout SHA is not evidence that an image with that tag exists in the registry. Select a realm name unique to this installation.

Run one installation command from the repository root:

```sh
helm upgrade --install workflow charts/workflow-delegation \
--namespace workflow-delegation --create-namespace \
--values /path/to/workflow-values.yaml --wait --timeout 35m
```

The chart performs the following operations:

1. Discover the OpenShift apps domain, SPIFFE installation, and RHBK instances with Helm `lookup`.
2. Report the selected existing services or missing dependencies in the setup Job logs and Helm notes.
3. Create missing Operator subscriptions and wait for their installed ClusterServiceVersions to succeed.
4. Wait for CRDs, create missing identity services or RHBK and PostgreSQL, and wait for readiness.
5. Reuse credential Secrets or create the demo caller and database credentials. Copy generated RHBK administrator credentials into the release namespace when needed.
6. Deploy application workloads and run the realm bootstrap hook.

When `mas.delegation.enabled=true`, provision three external Secrets: the PPE API-key identity directory, distinct API and Worker service keys, and a MAS-accepted administrator bearer for observation and blueprint management. Set `mas.delegation.blueprintId` to the reviewed Agent A/B blueprint and configure its node UIDs. The values example lists the Secret names and keys. Keep raw credentials out of Helm values and source control. The delegation profile rejects test.captureTokens=true. Its Agents return and trace only the issuer, subject, audience, scope, issue time, and expiry needed by acceptance. Optional raw capture remains available only in the compatibility profile.

The observer bearer must match the existing MAS issuer, audience, and administrator allowlist. Refresh its Secret independently of the initiating `Token_A`; the adapter rereads the mounted file. An expired observer credential prevents reliable observation and cleanup. It does not prove that a workflow stopped.

`mas.delegation.enabled=true` selects the Praxis-owned adapter and PPE lifecycle profile. `mas.enableSpiffe=true` selects the optional Worker proxy compatibility profile. Praxis validates its caller JWT-SVID, but that identity does not authorize delegation lifecycle operations. These settings are mutually exclusive and disabled by default.

No external installer or repeated Helm invocation is required. The setup Job is a `pre-install,pre-upgrade` hook. Its weighted prerequisites include the temporary service account, RBAC, and manifest ConfigMap. Helm waits for the Job to succeed before installing application resources. Refer to [Helm chart hooks](https://helm.sh/docs/topics/charts_hooks/) for the lifecycle and cleanup semantics.

If a workload reports `ImagePullBackOff`, inspect its Pod events. A missing manifest requires a published tag. An authorization failure requires registry access through `imagePullSecrets` or a public repository. Changing the image tag does not grant registry access.

## Praxis-Owned MAS Integration

The opt-in delegation profile creates one MAS session and one isolated blueprint per execution. Praxis creates a run reference before submission and links the returned MAS Workflow ID afterward. MAS remains the only workflow orchestrator. The adapter calls public MAS HTTP APIs and never connects to Temporal.

The MAS front door exposes the following adapter operations in this profile:

- `POST /_praxis/mas/runs` with `{}` reserves a run reference.
- `POST /_praxis/mas/runs/<reference>/submit` with `{"inputs": {...}}` starts that run once.
- `GET /_praxis/mas/runs/<reference>` reads its lifecycle status.
- `GET /_praxis/mas/runs/<reference>/state` reads its results.
- `POST /_praxis/mas/runs/<reference>/cancel` requests cancellation.

The adapter checks ownership on public run operations. Clients retain the reserved reference if a submission response is lost; they must not submit graph work again to recover a timeout. The current initiating-credential profile supports ACME when its MAS bearer is also its RHBK `Token_A`. A separate Console bridge handoff remains an integration dependency.

Only these operations and the exact `/api/health/` and `/api/mas/api/health/` paths pass the public ingress guard. Direct MAS session, blueprint, administrator, and UI paths return HTTP 403 in this profile. The default compatibility profile retains its existing MAS front door. This restriction prevents direct resubmission from replacing a managed session's execution association and prevents unowned result reads.

The Worker proxy listens on `127.0.0.1:8090` inside the MAS Worker Pod. Per-run Agent base addresses and Agent Card interfaces use this loopback endpoint. The proxy injects its mounted Worker service key when forwarding to the adapter. The MAS container receives neither that key nor the API or observer credentials. The adapter authenticates Worker requests before looking up a reference and then supplies the existing Praxis lifecycle context.

The relay forwards server-sent events incrementally and revalidates the Worker and run on each reconnect. Each server admits eight request handlers before rejecting excess requests and limits reading each incoming request to 30 seconds, including headers and body. Each transport additionally limits in-flight egress to 16 requests, each stream to 10 MiB and five minutes, upstream idle time to 20 seconds, and downstream socket waits to 30 seconds. Clients drive reconnection and can supply Last-Event-ID. The demo cards still advertise streaming=false; local transport tests do not establish live MAS streaming acceptance. HTTP readiness supplies backpressure under saturation; TCP liveness checks avoid restarting a healthy process and losing its active run registry.

Network policies restrict the MAS API Service to Praxis and the adapter, and restrict the adapter Service to Praxis and MAS Worker Pods. The API adapter uses one replica with `Recreate` updates because its run registry is process-local. Restart survival is outside this initial profile. Observation uses eight workers; the 10,000-record capacity bounds retained run records, not cleanup latency. Slow MAS responses or a large pending queue can delay revocation. This demo does not promise a maximum cleanup time.

The profile's configuration does not establish live acceptance. The reviewed MAS baseline can mark a completed non-streaming Agent response as unsuccessful, and live deployment acceptance still requires credential and cleanup evidence. Keep these gates separate from chart and local routing checks.

## Existing Services and Selection

The discovery mode is enabled by default. It uses existing SPIFFE services when the cluster provides a Zero Trust Workload Identity Manager instance or the configured CSI driver. It derives the trust domain and OIDC bundle endpoint from the managed identity resources. For another SPIFFE installation, supply `spiffe.trustDomain` and `rhbk.bundleEndpoint` explicitly.

An existing RHBK instance can be reused without installing another Operator. If multiple suitable instances exist, set `discovery.rhbk.instanceName` and `discovery.rhbk.namespace`. The chart refuses an ambiguous selection. Set `rhbk.baseUrl` to select an unmanaged instance or an explicit HTTPS endpoint.

For an unmanaged RHBK endpoint, supply the administrative Secret named by `rhbk.bootstrap.adminSecret` in the release namespace. Set `rhbk.bootstrap.enabled=false` when the selected realm is already configured. That mode does not need administrator credentials.

When RHBK is absent, the chart provisions an Operator, an instance, and PostgreSQL. It selects the catalog's default Operator channel unless `operators.rhbk.channel` is set. The Operator selects its matching RHBK image unless `prerequisites.rhbk.image` is set. An existing Operator must watch the release namespace. Discovery refuses to overwrite a partial identity installation or adopt another Helm release's resources.

The chart mounts the ZTWIM CSI Workload API socket into Praxis, both Agents, and the ACME acceptance Job. Each application Deployment waits for its own JWT-SVID to be fetched and validated through the Workload API before its main container starts. The ACME test Job performs the same check and uses its workload identity to obtain a MAS client token. Praxis fetches a target-audience JWT-SVID for each Agent. Agents validate that identity through their local Workload API and validate the separate target OAuth token through RHBK keys.

The chart uses the `k8s.keycloak.org/v2beta1` Keycloak API. The selected RHBK Operator must serve this API version.

The selected RHBK version must support Standard Token Exchange, renewable requested token types, and the `federated-jwt` authenticator with the SPIFFE identity provider. Realm bootstrap verifies authenticator availability and fails with an explicit error if it is absent.

## Credentials and Realm Bootstrap

The hook reuses existing caller, database, and administrator Secrets. Generated credentials are created inside the setup Pod and never placed in Helm values or command arguments. Existing external service configuration is not overwritten.

The post-install realm bootstrap creates the dedicated realm, clients, scopes, and ACME test caller. It records the release identity and configuration fingerprint in realm attributes. Repeated installation checks these markers. It refuses an unowned realm or changed configuration rather than overwriting it. It does not reconcile manual realm changes or rotate an existing caller password.

The ACME federated client and acceptance job use the internal RHBK realm independently of `mas.identity.issuerUri`, which configures the MAS API's caller-token issuer. Set `mas.test.apiAudience` to override the audience on the ACME access token, or `mas.test.clientAssertionAudience` to override the SPIFFE JWT client-assertion audience. The current MAS validator accepts one issuer. Run ACME acceptance in a profile configured for the internal RHBK issuer; a simultaneous external Console issuer flow has not been demonstrated. Do not assume the baseline supports both issuers. The delegated acceptance job uses `mas.delegation.agentAUid` and `mas.delegation.agentBUid`. The compatibility profile uses `mas.test.expectedAgentAUid` and `mas.test.expectedAgentBUid`. Both profiles default to `agent_a` and `agent_b` from the demo blueprint; configure the UIDs of the selected blueprint.

The MAS ACME caller uses a client-credentials grant authenticated with its SPIFFE JWT assertion. In the delegation profile, bootstrap sets `client_credentials.use_refresh_token=true` on this client. This compatibility setting creates a persistent service-account session, which the requester's existing `SAME_SESSION` renewable exchange requires. The default compatibility profile does not set this attribute. The adapter does not retain the ACME client's initial refresh token; Praxis establishes and retains its own renewable credential through the existing exchange.

The selected RHBK build must support this persistent-session setting. The upstream implementation marks it as a compatibility option; do not infer support in another server version from this chart. Realm-wide refresh-token revocation settings remain unchanged. Any replacement token returned by refresh must replace the stored credential for the next acquisition.

Bootstrap refuses a changed realm configuration fingerprint and separately verifies the existing ACME client's attributes. Enabling the delegation profile against an existing ACME client without this setting fails its attribute check. Bootstrap does not migrate or overwrite that client. Apply an explicitly reviewed migration, or use a fresh isolated test realm. No live realm migration is performed by local chart verification.

Use a release name of at most 40 characters. The managed workload registration uses identities of this form:

```text
spiffe://<trust-domain>/ns/<namespace>/sa/<release>-praxis
spiffe://<trust-domain>/ns/<namespace>/sa/<release>-acme-agent
```

## Validate and Test the Chart

Preview discovery against the connected cluster without installing resources:

```sh
helm template workflow charts/workflow-delegation \
--namespace workflow-delegation --values /path/to/workflow-values.yaml \
--dry-run=server
```

Helm `lookup` needs a live Kubernetes connection. An ordinary offline render does not discover cluster objects. Refer to [Using the lookup function](https://helm.sh/docs/chart_template_guide/functions_and_pipelines/#using-the-lookup-function).

After installation, run the functional acceptance Job:

```sh
helm test workflow --namespace workflow-delegation --logs --timeout 15m
```

The ACME acceptance Job sets `MAS_DELEGATION_ENABLED=true` in the delegation profile. Its adapter-aware caller reserves a run, submits through the public wrapper, reads owner-bound results, and requires cleanup plus successful results from both Agents. It uses `mas.delegation.blueprintId` and the adapter node UIDs; a second `mas.test.blueprintId` setting is unnecessary. Publish a Praxis-owned ACME app image with this caller support before live acceptance. The compatibility profile keeps the direct MAS session test. Do not treat that result as delegation acceptance. `X-Delegation-Subject-Token` is not consumed by unchanged MAS. The adapter supplies initiating authorization directly to Praxis; MAS source changes and image rebuilds remain outside scope. Refer to the [implementation plan](../../docs/IMPLEMENTATION.md) for current lifecycle, credential, and Console acceptance evidence.

### Verify Execution After the Initiating Token Expires

Use an isolated ACME test release with the internal issuer, compatible persistent-session client setting, PPE credentials, current observer credential, reviewed blueprint, and published Praxis-owned acceptance image already configured. Keep the existing Console release separate. Set the test deadline longer than the initial RHBK token lifetime plus workflow startup and execution time.

The `mas.worker.replicas` value pauses or resumes MAS execution without changing its source or connecting Praxis to Temporal. It defaults to one. On the configured test release, pause the Worker before starting the acceptance Job:

```sh
helm upgrade workflow-acme charts/workflow-delegation --namespace workflow-delegation-acme --reuse-values --set mas.worker.replicas=0 --set mas.test.enabled=true --set mas.test.requirePostExpiryTokens=true --wait
helm test workflow-acme --namespace workflow-delegation-acme --logs --timeout 15m
```

In another terminal, inspect the Job while `helm test` waits:

```sh
oc logs job/workflow-acme-acme-agent --namespace workflow-delegation-acme
```

The caller records `praxis_initiating_authorization` with the run reference and selected RHBK token claims, including `issued_at` and `expires_at`, without the raw token. Wait for `praxis_run_observed` to report `RUNNING` with the MAS Workflow ID, then wait until at least two seconds after the recorded initiating-token expiry. Resume the Worker from the second terminal:

```sh
helm upgrade workflow-acme charts/workflow-delegation --namespace workflow-delegation-acme --reuse-values --set mas.worker.replicas=1 --wait
```

Retain the run reference, MAS session and Workflow ID, initiating-token expiry, both Agents' token claims and task results, and final revocation evidence. The `mas.test.requirePostExpiryTokens=true` setting makes the managed caller require both Agents' token `iat` values to be after the initiating-token expiry. It also verifies both returned Agents' identities, issuer, original authorization subject, target audience, scope, completion state, workload identity, and token validity at validation time. Result-read authentication can renew separately; that renewal must not create another delegation. Confirm one INITIATE and no repeated bridge grant for that execution, and verify later acquisition is denied after REVOKE.

The reviewed MAS result-reporting defect still prevents successful-Agent acceptance. A workflow reaching `COMPLETED`, successful transport, or this documented procedure does not establish that acceptance passed. If the test stops early, restore the Worker replica count and retain the adapter for unresolved-run observation and cleanup. Set mas.test.requirePostExpiryTokens=false again before running an ordinary immediate-start test. No live expiry test is claimed by local chart verification.

For offline linting and explicit infrastructure configuration, set `discovery.enabled=false` and supply endpoints, trust settings, Secrets, and component enablement values manually. This mode preserves direct Helm resource management and requires the applicable CRDs to exist before installation.

## Inspect Installation Failures

Inspect the setup Job while the Helm command runs or after a failure:

```sh
oc logs job/workflow-setup --namespace workflow-delegation
oc get pods,jobs,routes --namespace workflow-delegation
oc get subscriptions,installplans --namespace workflow-delegation
oc logs job/workflow-bootstrap --namespace workflow-delegation
```

Retry partial RHBK provisioning with the same `helm upgrade --install` command. Partial SPIFFE provisioning or an OperatorGroup without its Subscription requires administrator inspection before retrying. The setup hook preserves infrastructure marked as belonging to this installation and creates missing resources. It refuses to adopt resources owned by another installation. A retry does not update existing infrastructure configuration.

The setup service account can create Routes and specify their hostnames through the `routes/custom-host` permission. It uses its own credentials; your kubeconfig credentials are not copied into the Job.

The setup and bootstrap hooks are deleted after success and retained after failure. A failed setup stops application installation. The setup Job has an overall deadline controlled by `setup.timeoutSeconds`; use a Helm timeout longer than that deadline. Manual InstallPlan approval, when configured, requires administrator approval before the Job can continue.

Refer to the [OpenShift demo guide](../../demo/openshift/README.md) for evidence collection. Recorded results from an earlier deployment do not establish that this chart has passed a live installation.

## Remove the Demo

Remove the application release and retained test Job:

```sh
helm uninstall workflow --namespace workflow-delegation
oc delete job workflow-acme-agent --namespace workflow-delegation --ignore-not-found
```

Infrastructure and Secrets provisioned by the setup hook remain for reuse. Helm does not track resources created by a hook Job as ordinary release resources. Remove those dedicated resources separately when they are no longer needed. Reused external services remain outside the release.

The realm created through Admin REST also remains. In explicit mode, infrastructure declared as ordinary chart resources follows the release lifecycle. Database PVCs remain after StatefulSet removal; deleting a database PVC destroys its stored realm data.
