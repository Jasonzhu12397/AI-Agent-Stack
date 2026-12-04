# Agent Pod, 节点时间同步与离线 CAPI 契约

本文约束裸金属部署时的四件事：Agent 的运行位置、节点镜像必须内置什么、chrony 如何按网络平面同步、以及 CAPI/Metal3 为什么不会在部署阶段访问 GitHub。

## 1. EPH Agent 与 Target Agent 运行在 Pod 中

`deploy/agents/eph-agent.yaml` 和 `deploy/agents/target-cluster-agent.yaml` 都是 Kubernetes `Deployment`：

- 命名空间：`ai-agent-system`
- EPH Agent：1 副本，Pod 标签 `ai-agent-stack.io/agent-runtime=pod`
- Target Agent：3 副本，反亲和，control-plane 节点选择
- 容器环境变量包含 `AGENT_RUNTIME=pod`、`AGENT_POD_NAME`、`AGENT_POD_NAMESPACE`
- `render_agent_deployment()` 生成的 EPH Agent Deployment 同样带 `AGENT_RUNTIME=pod` 与 Pod 标签

Agent 不再假设自己运行在宿主机上；它通过 ServiceAccount、挂载的 kubeconfig 与 Secret 完成 Metal3/CAPI 操作。

## 2. 节点镜像必须内置的二进制

所有 control-plane、worker 与 EPH Live OS 镜像必须内置：

- `kubeadm`
- `kubelet`
- `containerd`
- `kubectl`
- `chronyd`
- `ss`（control-plane 校验 UDP/123 监听）

CAPI 模板在每个节点执行 `preKubeadmCommands` 前先检查这些二进制；缺少任何一个都会在 kubeadm 启动前失败，不会尝试在线安装。Target Agent 的 chrony 脚本同样只使用镜像内 `chronyd`，不再执行 `apt-get/dnf/yum/zypper install`。

## 3. chrony 同步拓扑

### 3.1 EPH Live OS

EPH Live OS 同步外部 NTP。`render_cloud_init_seed()` 要求 `ntp_servers` 非空，并把 `render_chrony_script()` 写入 `/usr/local/bin/ai-agent-chrony.sh`，在 `kubeadm init` 之前执行。脚本在 30 次轮询内必须选中批准源且 `Leap status = Normal`，否则启动失败。

```yaml
ntp_servers:
  - 10.10.0.1
  - ntp.example.com
```

### 3.2 control-plane

control-plane 同步上游外部 NTP，同时作为 worker 的 NTP 服务端。必须显式 `allow` worker 的四个网络平面：

1. Kubernetes init 网络
2. external/data 网络
3. Rook-Ceph storage init 网络
4. Rook-Ceph storage external 网络

CAPI 的 `ntp.worker_networks` 必须覆盖上述 CIDR；渲染后的 chrony 配置逐条生成 `allow <cidr>`，并校验 UDP/123 已监听。

### 3.3 worker

worker 只同步 Ironic 内部 NTP 地址，不使用外部 NTP。由于 worker 跨 init、data、storage 多个平面，允许配置多个 Ironic 地址：

```yaml
ntp:
  control_plane_upstream_sources:
    - 10.10.0.1
    - ntp.example.com
  worker_ironic_sources:
    - 10.20.0.10   # Ironic on Kubernetes init network
    - 10.30.0.10   # Ironic on external/data network
    - 10.40.0.10   # Ironic on Rook-Ceph storage init network
    - 10.50.0.10   # Ironic on Rook-Ceph storage external network
  worker_networks:
    - 10.20.0.0/24
    - 10.30.0.0/24
    - 10.40.0.0/24
    - 10.50.0.0/24
```

Target Agent 的环境变量可以用 `IRONIC_INTERNAL_NTP_IPS` 传逗号分隔列表，或继续使用 `IRONIC_INTERNAL_NTP_IP` 传单值；代码会统一规范化为有序、去重的地址列表。worker 的 `preKubeadmCommands` 中写入同一组 `server` 行，同步门禁校验所有源中至少一个被选中。

## 4. CAPI/Metal3 离线安装

- CAPI、CAPM3、BMO、Ironic、cert-manager、IPAM 清单已 vendored 到 `deploy/offline/addons/control-stack`，镜像内路径 `/opt/addons/control-stack`
- EPH Agent 构建阶段把 `clusterctl`、`kubectl` 与清单复制进镜像
- Target Agent 镜像也内置 `clusterctl`，`clusterctl move` 在 Pod 内可执行
- `CLUSTERCTL_DISABLE_VERSIONCHECK=true` 阻止 `clusterctl move` 在部署阶段做版本查询
- 控制面安装只使用 `kubectl apply` 本地清单，不执行 `clusterctl init`，不访问 GitHub 或 provider 仓库
- 离线包构建阶段可以下载二进制，但运行/部署阶段没有任何 GitHub 依赖

## 5. KubeVirt VM 遥测

本地 Agent 与外部 K8s Agent 都会采集：

- `kubectl get virtualmachines.kubevirt.io -A -o json`：VM 名称、命名空间、运行状态
- `kubectl top pods -A --selector kubevirt.io=virt-launcher -o json`：virt-launcher CPU/内存用量
- 按 `spec.template.spec.domain.cpu` 与内存 request 计算利用率百分比
- 最多上报 100 条，工作台按节点最新快照汇总 VM 总数、运行数与 CPU/内存曲线
