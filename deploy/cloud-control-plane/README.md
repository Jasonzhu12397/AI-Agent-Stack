# Cloud Control Plane deployment

This profile deploys the cloud-side AI Agent Studio Control Plane on a cloud VM (Alibaba Cloud or Tencent Cloud) using Docker Compose. PostgreSQL, Redis and Qdrant are external managed services; no development database or default credentials are bundled in this production profile. The Cloud Control, EPH and Target Agents are deployed as three independent runtimes using `../agents/deploy_agents.py` and the dedicated image build definitions.

## Runtime separation

The cloud deployment builds one platform image: the Rust API serves authentication, tenant/project control, durable state, Agent registry, approvals, task execution and command APIs. The web image serves the compiled Vue Studio and proxies to the API.

The Cloud Control, EPH and Target Agents are built from independent entrypoints and image definitions: `Dockerfile.cloud-control-agent`, `Dockerfile.eph-agent` and `Dockerfile.target-agent`. EPH and Target workloads use separate identities, credentials, ServiceAccounts and command allowlists. No shared Node Agent runtime or `Dockerfile.node-agent` image is part of the deployment.

Cloud Control owns durable orchestration, scheduling and command dispatch. The single-node EPH Agent owns bootstrap and source-side evidence. Target Agent owns CAPI Pivot, target adoption, BMH ownership migration, EPH cleanup and Worker provisioning. They communicate through the versioned Agent control/command contracts; none executes another Agent's entrypoint.

## Prerequisites

- Docker Engine and Docker Compose v2.
- A managed PostgreSQL database, Redis endpoint and Qdrant endpoint reachable from the cloud VM.
- A DNS name and HTTPS reverse proxy or cloud load balancer in front of the web service.
- Security group rules that expose only the HTTPS entry point. Keep API, PostgreSQL, Redis, Qdrant and Agent control traffic private.
- A strong production SECRET_KEY and TLS-enabled database/cache connections.

## Configure

Copy the example environment file and replace every example endpoint, password and hostname with real values from the cloud provider or secret manager:

~~~bash
cp .env.cloud.example .env.cloud
chmod 600 .env.cloud
~~~

Do not commit .env.cloud. Use a secret manager to provision the file on the VM. Set ALLOWED_HOSTS, CSRF_TRUSTED_ORIGINS and CORS_ALLOWED_ORIGINS to the actual public hostname. The web image uses a same-origin API base path and Nginx proxies /api, /health and /ws to the private Rust API service. Agent mTLS is available as an opt-in isolated Compose profile. It requires operator-provisioned server/client CA PEM files and explicit activation; see [Agent mutual TLS deployment contract](agent-mtls-deployment.md). Do not set mandatory enforcement until the ingress profile and Agent certificates are ready.

## Connect the platform to Cloud Control

Deployment creation in Studio no longer queues a platform `AgentCommand`. The platform API creates a Cloud Control deployment through the mTLS API, with the client certificate Common Name `platform-api`. Enable the bridge by adding the override file:

~~~bash
docker compose --env-file .env.cloud \
  -f deploy/docker-compose.cloud.yml \
  -f deploy/cloud-control-plane/docker-compose.cloud-control.yml \
  up -d --build api
~~~

Set `CLOUD_CONTROL_API_URL`, `CLOUD_CONTROL_CA_PEM_PATH`, `PLATFORM_API_CLIENT_PEM_PATH` and `PLATFORM_API_CLIENT_KEY_PATH` in `.env.cloud`. The CA must validate the Cloud Control server certificate; the client certificate must validate against the CA configured in `CLOUD_CONTROL_TLS_CLIENT_CA_FILE` on the Cloud Control Agent. Without these values the API returns `CLOUD_CONTROL_NOT_CONFIGURED` and does not create a deployment.

## Build and deploy

~~~bash
python3 deploy/cloud-control-plane/deploy_cloud_control.py
Create the first administrator through `/api/v1/auth/register/` or the Rust provisioning workflow.
docker compose --env-file .env.cloud -f deploy/docker-compose.cloud.yml logs -f api web
~~~

The Rust API container applies SQL migrations before starting Axum. Nginx serves the compiled Vue Studio on port 8080 and proxies browser API and WebSocket requests to the private API service. To enable the dedicated Agent ingress, configure the certificate paths and network CIDRs in .env.cloud, set COMPOSE_PROFILES=agent-mtls and AGENT_MTLS_REQUIRED=true, then redeploy. HAProxy listens on port 8443 by default and requires verified client certificates. Bind the service to loopback by default and terminate TLS with the cloud load balancer or a host reverse proxy. If a load balancer connects directly to port 8080, set WEB_BIND_ADDRESS=0.0.0.0 and restrict the security group to the load balancer source ranges.

## Verify

- Open the HTTPS hostname and sign in with an administrator created through the registration or provisioning API.
- Check /health/live and /health/ready through the same HTTPS hostname.
- Verify API and WebSocket access through the proxy.
- Verify API, PostgreSQL, Redis and Qdrant connectivity from the cloud network.
- Enroll EPH and Target Agents in Studio and deploy them with the two-context Agent deployment helper.
- Create a cluster deployment in Studio and confirm Cloud Control accepted it (`status=provisioning`, `plan_result.cloud_control.deployment_id`).

This profile deploys the cloud Control Plane containers only. It does not configure cloud IAM, managed database backups, WAF, TLS certificates, provider-specific private networking, Kubernetes CNI, Ironic/BMC reachability, or physical hardware. Those are environment-specific operational requirements and must be completed before production traffic.
