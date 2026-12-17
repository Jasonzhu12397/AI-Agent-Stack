export type IronicWorkloadValues = {
  enabled: boolean;
  credentialsName: string;
  version: string;
  ironicImage: string;
  ramdiskDownloaderImage: string;
  keepalivedImage: string;
  interfaceName: string;
  ipAddress: string;
  highAvailability?: boolean;
  dhcpNetworkCidr?: string;
  dhcpRangeBegin?: string;
  dhcpRangeEnd?: string;
  dhcpGatewayAddress?: string;
  dhcpDnsAddress?: string;
  dhcpServeDns?: boolean;
};

export type IronicWorkloadResult = {
  spec: Record<string, unknown> | null;
  missing: string[];
};

const REQUIRED_LABELS: Array<[keyof Omit<IronicWorkloadValues, "enabled">, string]> = [
  ["credentialsName", "API credentials name"],
  ["version", "Ironic version"],
  ["ironicImage", "Ironic image"],
  ["ramdiskDownloaderImage", "Deploy ramdisk downloader image"],
  ["keepalivedImage", "Keepalived image"],
  ["interfaceName", "Provisioning interface"],
  ["ipAddress", "Provisioning IP address"],
];

export function buildIronicWorkload(values: IronicWorkloadValues): IronicWorkloadResult {
  if (!values.enabled) return { spec: null, missing: [] };
  const missing: string[] = [];
  for (const [key, label] of REQUIRED_LABELS) {
    const value = values[key];
    if (typeof value !== "string" || !value.trim()) missing.push(label);
  }
  const dhcpValues = [
    values.dhcpNetworkCidr,
    values.dhcpRangeBegin,
    values.dhcpRangeEnd,
  ];
  const dhcpEnabled = dhcpValues.some((value) => Boolean(value?.trim()));
  if (dhcpEnabled) {
    if (!values.dhcpNetworkCidr?.trim()) missing.push("PXE DHCP network CIDR");
    if (!values.dhcpRangeBegin?.trim()) missing.push("PXE DHCP range start");
    if (!values.dhcpRangeEnd?.trim()) missing.push("PXE DHCP range end");
    if (values.highAvailability) {
      missing.push("Ironic DHCP cannot be combined with high availability");
    }
    if (values.dhcpServeDns && values.dhcpDnsAddress?.trim()) {
      missing.push("Choose either DHCP DNS address or Serve DNS, not both");
    }
  }
  if (missing.length) return { spec: null, missing };
  const networking: Record<string, unknown> = {
    interface: values.interfaceName.trim(),
    ip_address: values.ipAddress.trim(),
  };
  if (dhcpEnabled) {
    networking.dhcp = {
      network_cidr: values.dhcpNetworkCidr!.trim(),
      range_begin: values.dhcpRangeBegin!.trim(),
      range_end: values.dhcpRangeEnd!.trim(),
      ...(values.dhcpGatewayAddress?.trim()
        ? { gateway_address: values.dhcpGatewayAddress.trim() }
        : {}),
      ...(values.dhcpDnsAddress?.trim()
        ? { dns_address: values.dhcpDnsAddress.trim() }
        : {}),
      ...(values.dhcpServeDns ? { serve_dns: true } : {}),
    };
  }
  return {
    missing: [],
    spec: {
      api_credentials_name: values.credentialsName.trim(),
      version: values.version.trim(),
      images: {
        ironic: values.ironicImage.trim(),
        deploy_ramdisk_downloader: values.ramdiskDownloaderImage.trim(),
        keepalived: values.keepalivedImage.trim(),
      },
      ...(values.highAvailability ? { high_availability: true } : {}),
      networking,
    },
  };
}

export function ironicWorkloadConfigured(spec: unknown): boolean {
  if (!spec || typeof spec !== "object" || Array.isArray(spec)) return false;
  const ironic = (spec as Record<string, unknown>).ironic;
  return Boolean(ironic) && typeof ironic === "object" && !Array.isArray(ironic);
}

export function ironicWorkloadTemplate(values: IronicWorkloadValues): string {
  if (!values.enabled) return "";
  const result = buildIronicWorkload(values);
  if (!result.spec) {
    return "Missing: " + result.missing.join(", ");
  }
  return JSON.stringify({ ironic: result.spec }, null, 2);
}
