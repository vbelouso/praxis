# Workflow Delegation Helm Chart

The chart installs the OpenShift workflow delegation demo with one Helm command. It discovers existing RHBK and SPIFFE services, provisions missing dependencies, and waits for them before deploying Praxis, MAS as the workflow orchestrator, both Agents, and the ACME-to-MAS acceptance caller. There is no separate Rust Orchestrator deployment.

The chart pins MAS to the reviewed baseline image digest. That baseline does not implement the proposed Praxis delegation lifecycle or the `X-Delegation-Subject-Token` submit header. This Praxis repository does not change MAS source code. Praxis integrates through public MAS HTTP and A2A interfaces; it does not query or connect to Temporal.

Praxis uses restart-destructive in-memory delegation stores in this demo. A newly provisioned RHBK instance and PostgreSQL database each use one replica. These settings validate the lifecycle and do not provide production high availability.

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

When `mas.delegation.enabled=true`, provision the API-key identity directory and distinct MAS API and Worker service keys as external Secrets before installing. The values example lists the Secret names and keys. Keep the raw keys out of Helm values and source control.

`mas.delegation.enabled=true` selects the PPE profile: the MAS API key can INITIATE and compensate a failed submission, and the Worker key can ACQUIRE and REVOKE. `mas.enableSpiffe=true` selects the optional Worker proxy compatibility profile. Praxis validates its caller JWT-SVID, but that identity does not authorize delegation lifecycle operations; the current proxy also omits the required workflow context. These settings are mutually exclusive. Neither profile is enabled for lifecycle authentication by default.

No external installer or repeated Helm invocation is required. The setup Job is a `pre-install,pre-upgrade` hook. Its weighted prerequisites include the temporary service account, RBAC, and manifest ConfigMap. Helm waits for the Job to succeed before installing application resources. Refer to [Helm chart hooks](https://helm.sh/docs/topics/charts_hooks/) for the lifecycle and cleanup semantics.

If a workload reports `ImagePullBackOff`, inspect its Pod events. A missing manifest requires a published tag. An authorization failure requires registry access through `imagePullSecrets` or a public repository. Changing the image tag does not grant registry access.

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

The ACME federated client and acceptance job use the internal RHBK realm independently of `mas.identity.issuerUri`, which configures the MAS API's caller-token issuer. Set `mas.test.apiAudience` to override the audience on the ACME access token, or `mas.test.clientAssertionAudience` to override the SPIFFE JWT client-assertion audience. The current MAS validator accepts one issuer. Run ACME acceptance in a profile configured for the internal RHBK issuer; a simultaneous external Console issuer flow has not been demonstrated. Do not assume the baseline supports both issuers. The acceptance job expects successful results from the configured `mas.test.expectedAgentAUid` and `mas.test.expectedAgentBUid` nodes; both default to `agent_a` and `agent_b` from the demo blueprint and must be changed for another blueprint.

The MAS ACME caller uses a client-credentials grant authenticated with its SPIFFE JWT assertion. Historical password-grant evidence does not verify renewability of this service-account credential.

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

The ACME acceptance Job submits through MAS with its caller `Authorization` bearer and supplies its internal RHBK access token in `X-Delegation-Subject-Token`. This header is unused scaffolding, not an established handoff contract. The pinned MAS baseline does not parse or forward this header and does not implement the Praxis delegation lifecycle. The acceptance Job does not verify Praxis INITIATE, ACQUIRE, target token claims, refresh-token rotation, or REVOKE. MAS source changes and image rebuilds are outside the integration scope. SPIKE-06 in the [implementation plan](../../docs/IMPLEMENTATION.md) records the tested public-interface limits; DEC-14 tracks the unresolved correlation/lifecycle contract. Direct Temporal access is excluded. The proposed delegation environment variables are also unused by the baseline; rendering them does not enable delegation.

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
