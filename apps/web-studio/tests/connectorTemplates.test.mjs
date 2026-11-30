import test from "node:test";
import assert from "node:assert/strict";
import {
  connectorTemplates,
  buildConnectorTemplatePayload,
  findConnectorTemplate,
} from "../src/domain/connectorTemplates.ts";
import { validatePluginConnectionInput } from "../src/domain/pluginConnection.ts";

const byId = (id) => {
  const template = connectorTemplates.find((item) => item.id === id);
  assert.ok(template, `missing connector template: ${id}`);
  return template;
};

const toolByName = (template, name) => {
  const tool = template.payload.tools.find((item) => item.name === name);
  assert.ok(tool, `missing tool ${name} in ${template.id}`);
  return tool;
};

test("connector template identifiers and plugin keys are unique", () => {
  const ids = connectorTemplates.map((item) => item.id);
  const pluginKeys = connectorTemplates.map((item) => item.payload.plugin_key);
  assert.equal(new Set(ids).size, ids.length);
  assert.equal(new Set(pluginKeys).size, pluginKeys.length);
  for (const template of connectorTemplates) {
    assert.equal(typeof template.payload.plugin_key, "string");
    assert.ok(template.payload.plugin_key.length > 0);
    assert.equal(template.payload.connector_type, "http");
  }
});

test("HTTP operation mappings reference declared tool input properties", () => {
  for (const template of connectorTemplates) {
    const http = template.payload.manifest.http;
    assert.ok(http.base_url.startsWith("https://"));
    assert.equal(new URL(http.base_url).hostname, template.host);
    for (const [operationName, operation] of Object.entries(http.operations)) {
      const tool = toolByName(template, operationName);
      const properties = tool.input_schema.properties ?? {};
      for (const argumentName of Object.values(operation.query_params ?? {})) {
        assert.ok(
          Object.hasOwn(properties, argumentName),
          `${template.id}/${operationName} maps undeclared query argument ${argumentName}`,
        );
      }
      for (const argumentName of Object.values(operation.path_params ?? {})) {
        assert.ok(
          Object.hasOwn(properties, argumentName),
          `${template.id}/${operationName} maps undeclared path argument ${argumentName}`,
        );
      }
      if (operation.body_param) {
        assert.ok(
          Object.hasOwn(properties, operation.body_param),
          `${template.id}/${operationName} maps undeclared body argument ${operation.body_param}`,
        );
      }
    }
  }
});

test("Baidu nearby search uses the correct endpoint and server-side AK", () => {
  const template = byId("baidu-map-places");
  const http = template.payload.manifest.http;
  const operation = http.operations["search-baidu-places-around"];
  const tool = toolByName(template, "search-baidu-places-around");
  assert.equal(template.host, "api.map.baidu.com");
  assert.equal(operation.method, "GET");
  assert.equal(operation.path, "/place/v3/around");
  assert.equal(operation.auth_query_parameter, "ak");
  assert.equal(http.auth_required, true);
  assert.deepEqual(tool.required_permissions, ["baidu:places:read"]);
  assert.equal(tool.risk_level, "low");
  assert.equal(tool.idempotency_mode, "read_only");
});

test("Baidu nearby search validates coordinate order and bounded pagination", () => {
  const tool = toolByName(byId("baidu-map-places"), "search-baidu-places-around");
  const schema = tool.input_schema;
  assert.deepEqual(schema.required, ["query", "location", "output"]);
  assert.match(schema.properties.location.pattern, /\\d\{1,2\}/);
  assert.equal(schema.properties.radius.minimum, 1);
  assert.equal(schema.properties.radius.maximum, 50000);
  assert.equal(schema.properties.page_size.minimum, 1);
  assert.equal(schema.properties.page_size.maximum, 20);
  assert.equal(schema.properties.page_num.minimum, 0);
  assert.equal(schema.properties.page_num.maximum, 100);
  assert.deepEqual(schema.properties.coord_type.enum, [1, 2, 3, 4]);
  assert.deepEqual(schema.properties.output.enum, ["json"]);
});

test("Baidu place details requires either uid or uids", () => {
  const tool = toolByName(byId("baidu-map-places"), "get-baidu-place-details");
  assert.deepEqual(tool.input_schema.anyOf, [
    { required: ["uid"] },
    { required: ["uids"] },
  ]);
});

test("template payload builder returns an isolated deep copy", () => {
  const first = buildConnectorTemplatePayload("baidu-map-places");
  first.manifest.http.base_url = "https://invalid.example";
  const second = buildConnectorTemplatePayload("baidu-map-places");
  assert.equal(second.manifest.http.base_url, "https://api.map.baidu.com");
  assert.throws(() => buildConnectorTemplatePayload("missing-template"), /Unknown connector template/);
});

test("plugin connection references are validated before submission", () => {
  assert.equal(validatePluginConnectionInput("Weather", "none", ""), null);
  assert.equal(validatePluginConnectionInput("Maps", "credential_ref", "vault://maps/baidu-ak"), null);
  assert.equal(validatePluginConnectionInput("OAuth", "oauth_ref", "secret://providers/google"), null);
  assert.match(validatePluginConnectionInput("", "none", "") ?? "", /name is required/i);
  assert.match(validatePluginConnectionInput("x".repeat(121), "none", "") ?? "", /120 characters/i);
  assert.match(validatePluginConnectionInput("Maps", "credential_ref", "") ?? "", /secret-manager reference/i);
  assert.match(validatePluginConnectionInput("Maps", "credential_ref", "https://user:password@example.com/key") ?? "", /secret-manager reference/i);
  assert.match(validatePluginConnectionInput("Maps", "credential_ref", "https://example.com/key") ?? "", /secret-manager reference/i);
  assert.match(validatePluginConnectionInput("Maps", "credential_ref", "token://maps/production") ?? "", /secret-manager reference/i);
  assert.equal(validatePluginConnectionInput("Maps", "credential_ref", "vault://maps/production"), null);
  assert.equal(validatePluginConnectionInput("Maps", "credential_ref", "op://Engineering/Maps/API-Key"), null);
  assert.match(validatePluginConnectionInput("Maps", "none", "vault://maps/key") ?? "", /not allowed/i);
});

test("Open-Meteo air quality connector exposes bounded PM and AQI forecasts", () => {
  const template = byId("open-meteo-air-quality");
  const http = template.payload.manifest.http;
  const operation = http.operations["read-hourly-air-quality"];
  const tool = toolByName(template, "read-hourly-air-quality");
  const schema = tool.input_schema;

  assert.equal(template.host, "air-quality-api.open-meteo.com");
  assert.equal(template.auth, "none");
  assert.equal(http.base_url, "https://air-quality-api.open-meteo.com");
  assert.equal(operation.path, "/v1/air-quality");
  assert.equal(operation.method, "GET");
  assert.deepEqual(schema.required, ["latitude", "longitude", "hourly"]);
  assert.equal(schema.properties.forecast_days.minimum, 1);
  assert.equal(schema.properties.forecast_days.maximum, 5);
  assert.equal(Object.hasOwn(schema.properties, "forecast_hours"), false);
  assert.ok(schema.properties.hourly.enum.some((value) => value.includes("pm2_5") && value.includes("pm10") && value.includes("us_aqi") && value.includes("european_aqi")));
  assert.deepEqual(tool.required_permissions, ["weather:air-quality:read"]);
  assert.equal(tool.risk_level, "low");
  assert.equal(tool.idempotency_mode, "read_only");
});

test("installed connector guidance resolves only by exact plugin key", () => {
  assert.equal(findConnectorTemplate("amap-places")?.id, "amap-places");
  assert.equal(findConnectorTemplate("open-meteo-weather")?.auth, "none");
  assert.equal(findConnectorTemplate("unknown-connector"), undefined);
  assert.equal(findConnectorTemplate(undefined), undefined);
});


test("Google Maps Places template uses read-only Places API New with server-side API key", () => {
  const template = byId("google-maps-places");
  const http = template.payload.manifest.http;
  const operation = http.operations["search-places"];
  const tool = toolByName(template, "search-places");
  assert.equal(template.host, "places.googleapis.com");
  assert.equal(http.base_url, "https://places.googleapis.com/v1");
  assert.equal(http.auth_required, true);
  assert.equal(template.auth, "credential_ref");
  assert.equal(operation.method, "POST");
  assert.equal(operation.path, "/places:searchText");
  assert.equal(operation.read_only, true);
  assert.equal(operation.body_param, "request");
  assert.deepEqual(operation.headers, {
    "X-Goog-FieldMask": "places.id,places.displayName,places.formattedAddress",
  });
  assert.equal(http.health_check.auth_query_parameter, undefined);
  assert.equal(http.health_check.headers["X-Goog-FieldMask"], operation.headers["X-Goog-FieldMask"]);
  assert.deepEqual(tool.required_permissions, ["maps:places:read"]);
  assert.equal(tool.risk_level, "low");
  assert.equal(tool.idempotency_mode, "read_only");
  assert.deepEqual(tool.input_schema.required, ["request"]);
  assert.equal(tool.input_schema.properties.request.properties.textQuery.maxLength, 300);
});
