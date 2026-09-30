// siphon-pbx's MCP endpoint through the official MCP client, once for each way the client settles on a
// protocol revision. Run by deploy/e2e/mcp.sh, which sets MCP_URL, MCP_TOKEN and MCP_FLOW_ID after
// publishing the flow below.

import assert from 'node:assert/strict';
import { Client, StreamableHTTPClientTransport, UnauthorizedError } from '@modelcontextprotocol/client';

function required(name) {
  const value = process.env[name];
  if (!value) {
    throw new Error(`${name} is not set`);
  }
  return value;
}

const url = new URL(required('MCP_URL'));
const token = required('MCP_TOKEN');
const flowId = required('MCP_FLOW_ID');

// The flow mcp.sh publishes, as the server writes it back.
//
// Note the asymmetry, which is deliberate: mcp.sh publishes an inbound block with `numbers` alone, the
// way a client written before blocks of numbers existed does, and the server fills the rest in. So this
// literal carries `ranges` and `catch_all` while the one that was sent does not, and the pair proves both
// halves — that such a client is still accepted, and what a client reading a flow back has to expect.
const closedLine = {
  name: 'Closed line',
  nodes: [
    {
      id: 'inbound',
      position: { x: 0, y: 0 },
      block: { type: 'inbound', numbers: ['+15550100'], ranges: [], catch_all: false },
    },
    { id: 'bye', position: { x: 200, y: 0 }, block: { type: 'hang_up' } },
  ],
  edges: [{ from: 'inbound', port: 'next', to: 'bye' }],
};

async function connect(mode, bearer) {
  const client = new Client({ name: 'siphon-pbx-e2e', version: '1.0.0' }, { versionNegotiation: { mode } });
  const transport = new StreamableHTTPClientTransport(url, {
    authProvider: { token: async () => bearer },
  });
  await client.connect(transport);
  return client;
}

// A tool call that must succeed; its structured content.
async function call(client, label, name, args) {
  const result = await client.callTool({ name, arguments: args });
  assert.equal(result.isError, false, `${label} ${name}: ${JSON.stringify(result.content)}`);
  return result.structuredContent;
}

const generations = [
  { mode: 'legacy', era: 'legacy' },
  { mode: 'auto', era: 'modern' },
  { mode: { pin: '2026-07-28' }, era: 'modern' },
];

for (const { mode, era } of generations) {
  const label = JSON.stringify(mode);
  const client = await connect(mode, token);
  try {
    assert.equal(client.getProtocolEra(), era, `${label}: the protocol generation spoken`);

    const { resources } = await client.listResources();
    assert.deepEqual(
      resources.map((resource) => resource.uri),
      ['siphon-pbx://block-catalogue', 'siphon-pbx://flow-schema'],
      label,
    );
    const { contents } = await client.readResource({ uri: 'siphon-pbx://flow-schema' });
    assert.equal(contents[0].mimeType, 'application/schema+json', label);
    const schema = JSON.parse(contents[0].text);

    const { tools } = await client.listTools();
    assert.deepEqual(
      tools.map((tool) => tool.name),
      ['list_flows', 'get_flow', 'get_flow_version', 'get_flow_schema', 'list_directory', 'validate_flow', 'simulate_flow'],
      label,
    );

    const { flows } = await call(client, label, 'list_flows', {});
    assert.equal(flows.length, 1, label);
    assert.equal(flows[0].id, flowId, label);
    assert.equal(flows[0].live_version, 1, label);

    const flow = await call(client, label, 'get_flow', { flow_id: flowId });
    assert.deepEqual(flow.draft, closedLine, label);
    assert.deepEqual(flow.validation, { issues: [] }, label);

    const version = await call(client, label, 'get_flow_version', { flow_id: flowId, version: 1 });
    assert.deepEqual(version.flow, closedLine, label);

    assert.deepEqual(await call(client, label, 'get_flow_schema', {}), schema, label);

    const directory = await call(client, label, 'list_directory', {});
    assert.deepEqual(
      directory.extensions.map((extension) => extension.number),
      ['201', '202', '203'],
      label,
    );
    // A voice block names a bot by id, so the ids have to be discoverable by whoever writes the document.
    // This organisation has no bot, which is what an empty list says; what matters here is that the key is
    // served at all, and that it carries no endpoint — a flows:read token has no business with one.
    assert.deepEqual(directory.voice_bots, [], label);

    assert.deepEqual(await call(client, label, 'validate_flow', { flow: closedLine }), { issues: [] }, label);

    const simulation = await call(client, label, 'simulate_flow', {
      flow: closedLine,
      local_time: '2026-09-16T10:00:00',
      caller_number: '+15550142',
    });
    assert.deepEqual(simulation.path, ['inbound', 'bye'], label);
    assert.equal(simulation.dialled_number, '+15550100', label);

    // A mistake the caller can put right comes back as a tool error, not a thrown protocol error.
    const refused = await client.callTool({ name: 'get_flow', arguments: {} });
    assert.equal(refused.isError, true, `${label}: get_flow without a flow_id`);

    console.log(`${label}: ${era} generation, resources, tools and calls as expected`);
  } finally {
    await client.close();
  }
}

// A token that is not one is refused before anything is served, in either generation.
const wrong = `spbx_${'0'.repeat(64)}`;
for (const mode of ['legacy', 'auto']) {
  await assert.rejects(connect(mode, wrong), UnauthorizedError, `${JSON.stringify(mode)}: a wrong token`);
}
console.log('a wrong token is refused as unauthorised');
