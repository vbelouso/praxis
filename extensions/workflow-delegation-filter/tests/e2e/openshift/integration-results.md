# OpenShift Integration Results

A complete integration run passed on 18 October 2026 against SPIRE, RHBK, Praxis, and two downstream Agents. The independent verifier reported 21 of 21 checks passing and validated the carried tokens against the RHBK realm's live JSON Web Key Set (JWKS).

The run verified that:

- Agent A and Agent B received distinct credentials with their configured audiences.
- Both credentials preserved the initiating OAuth subject.
- Agent B completed a request after the initiating access token expired.
- No internal workflow headers reached either Agent.
- REVOKE returned HTTP 204, and a later ACQUIRE returned HTTP 403.

The integration caller and Agents are test workloads. The run validates the configured SPIFFE and RHBK integration; it does not certify every customer realm, target policy, or workload identity configuration.

The Helm acceptance environment can record raw Bearer credentials when `test.captureTokens=true`. Keep that option disabled for ordinary runs. The default evidence contains decoded claims and correlation identifiers without raw token values.

The Helm charts passed local linting and rendering. The recorded live run does not validate the Helm installation path.
