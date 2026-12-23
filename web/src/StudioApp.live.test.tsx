import { execFileSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import type { Duplex } from 'node:stream';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import { StudioApp } from './StudioApp';

function resolveGrafrBinary(): string {
  const repoRoot = path.resolve(__dirname, '../..');
  const binName = process.platform === 'win32' ? 'grafr.exe' : 'grafr';
  const debugBin = path.join(repoRoot, 'target', 'debug', binName);
  if (!fs.existsSync(debugBin)) {
    execFileSync('cargo', ['build', '--bin', 'grafr'], {
      cwd: repoRoot,
      stdio: 'inherit',
    });
  }
  return debugBin;
}

function makeLiveWebSocketClass(port: number, cookieJar: Map<string, string>) {
  return class LiveLoopbackWebSocket {
    static readonly CONNECTING = 0;
    static readonly OPEN = 1;
    static readonly CLOSING = 2;
    static readonly CLOSED = 3;

    readonly url: string;
    readyState = LiveLoopbackWebSocket.CONNECTING;
    onopen: ((ev: Event) => void) | null = null;
    onmessage: ((ev: MessageEvent) => void) | null = null;
    onclose: ((ev: CloseEvent) => void) | null = null;
    onerror: ((ev: Event) => void) | null = null;

    private socket: Duplex | null = null;
    private buffer = Buffer.alloc(0);

    constructor(rawUrl: string | URL) {
      this.url = String(rawUrl);
      const parsed = new URL(this.url);
      const cookieHeader = Array.from(cookieJar.entries())
        .map(([k, v]) => `${k}=${v}`)
        .join('; ');
      const secKey = crypto.randomBytes(16).toString('base64');

      const req = http.request({
        host: '127.0.0.1',
        port,
        path: `${parsed.pathname}${parsed.search}`,
        headers: {
          Host: `127.0.0.1:${port}`,
          Origin: `http://127.0.0.1:${port}`,
          Connection: 'Upgrade',
          Upgrade: 'websocket',
          'Sec-WebSocket-Version': '13',
          'Sec-WebSocket-Key': secKey,
          ...(cookieHeader ? { Cookie: cookieHeader } : {}),
        },
      });

      req.on('upgrade', (_res, socket, head) => {
        this.socket = socket;
        this.readyState = LiveLoopbackWebSocket.OPEN;
        if (head.length > 0) {
          this.handleIncomingBytes(head);
        }
        socket.on('data', (chunk: Buffer) => {
          this.handleIncomingBytes(chunk);
        });
        socket.on('close', () => {
          if (this.readyState !== LiveLoopbackWebSocket.CLOSED) {
            this.readyState = LiveLoopbackWebSocket.CLOSED;
            this.onclose?.(new CloseEvent('close'));
          }
        });
        socket.on('error', () => {
          this.onerror?.(new Event('error'));
        });
        this.onopen?.(new Event('open'));
      });

      req.on('error', () => {
        this.readyState = LiveLoopbackWebSocket.CLOSED;
        this.onerror?.(new Event('error'));
      });

      req.end();
    }

    send(data: string) {
      if (!this.socket || this.readyState !== LiveLoopbackWebSocket.OPEN) {
        return;
      }
      this.sendMaskedFrame(0x1, Buffer.from(data, 'utf8'));
    }

    close() {
      if (this.readyState === LiveLoopbackWebSocket.CLOSED) {
        return;
      }
      this.readyState = LiveLoopbackWebSocket.CLOSED;
      if (this.socket && !this.socket.destroyed) {
        this.sendMaskedFrame(0x8, Buffer.alloc(0));
        this.socket.end();
      }
      this.onclose?.(new CloseEvent('close'));
    }

    private sendMaskedFrame(opcode: number, payload: Buffer) {
      if (!this.socket || this.socket.destroyed) {
        return;
      }
      const len = payload.length;
      const mask = crypto.randomBytes(4);
      const header =
        len < 126
          ? Buffer.from([0x80 | opcode, 0x80 | len])
          : Buffer.from([0x80 | opcode, 0x80 | 126, (len >> 8) & 0xff, len & 0xff]);
      const masked = Buffer.allocUnsafe(len);
      for (let i = 0; i < len; i += 1) {
        masked[i] = payload[i]! ^ mask[i % 4]!;
      }
      this.socket.write(Buffer.concat([header, mask, masked]));
    }

    private handleIncomingBytes(chunk: Buffer) {
      this.buffer = Buffer.concat([this.buffer, chunk]);
      while (this.buffer.length >= 2) {
        const firstByte = this.buffer[0]!;
        const secondByte = this.buffer[1]!;
        const opcode = firstByte & 0x0f;
        const isMasked = (secondByte & 0x80) !== 0;
        let payloadLen = secondByte & 0x7f;
        let offset = 2;

        if (payloadLen === 126) {
          if (this.buffer.length < 4) return;
          payloadLen = this.buffer.readUInt16BE(2);
          offset = 4;
        } else if (payloadLen === 127) {
          if (this.buffer.length < 10) return;
          const bigLen = this.buffer.readBigUInt64BE(2);
          payloadLen = Number(bigLen);
          offset = 10;
        }

        const maskLen = isMasked ? 4 : 0;
        if (this.buffer.length < offset + maskLen + payloadLen) {
          return;
        }

        let payload = this.buffer.subarray(
          offset + maskLen,
          offset + maskLen + payloadLen,
        );
        if (isMasked) {
          const maskKey = this.buffer.subarray(offset, offset + 4);
          const unmasked = Buffer.allocUnsafe(payloadLen);
          for (let i = 0; i < payloadLen; i += 1) {
            unmasked[i] = payload[i]! ^ maskKey[i % 4]!;
          }
          payload = unmasked;
        }

        this.buffer = this.buffer.subarray(offset + maskLen + payloadLen);

        if (opcode === 0x1) {
          const text = payload.toString('utf8');
          this.onmessage?.(new MessageEvent('message', { data: text }));
        } else if (opcode === 0x9) {
          this.sendMaskedFrame(0xA, payload);
        } else if (opcode === 0x8) {
          this.close();
          return;
        }
      }
    }
  };
}

describe('Grafr Visual Graph Studio (Live Daemon Secondary Seam)', () => {
  const originalFetch = globalThis.fetch;
  const originalWebSocket = globalThis.WebSocket;

  let tempRepoDir: string | null = null;
  let grafrBinPath: string | null = null;

  beforeAll(() => {
    grafrBinPath = resolveGrafrBinary();
  }, 600_000);

  afterEach(() => {
    globalThis.fetch = originalFetch;
    globalThis.WebSocket = originalWebSocket;
    window.history.replaceState(null, '', '/');

    if (tempRepoDir && grafrBinPath) {
      try {
        execFileSync(grafrBinPath, ['daemon', 'stop'], {
          cwd: tempRepoDir,
          stdio: 'pipe',
        });
      } catch {
        // ignore if already stopped
      }
    }
    if (tempRepoDir) {
      fs.rmSync(tempRepoDir, { recursive: true, force: true });
      tempRepoDir = null;
    }
  });

  it(
    'exercises real token cookie bootstrap, live WS events, 3-level drill-down, Change Plan write-through, SHACL template install, and SPARQL canvas highlight against a live worktree daemon',
    async () => {
      const binPath = grafrBinPath ?? resolveGrafrBinary();
      grafrBinPath = binPath;
      tempRepoDir = fs.mkdtempSync(path.join(os.tmpdir(), 'grafr-live-studio-'));

      fs.mkdirSync(path.join(tempRepoDir, 'src'), { recursive: true });
      fs.mkdirSync(path.join(tempRepoDir, 'migrations'), { recursive: true });

      fs.writeFileSync(
        path.join(tempRepoDir, 'Cargo.toml'),
        '[package]\nname = "live-studio-demo"\nversion = "0.1.0"\nedition = "2024"\n',
      );
      fs.writeFileSync(
        path.join(tempRepoDir, 'src/lib.rs'),
        'pub mod orders;\n',
      );
      fs.writeFileSync(
        path.join(tempRepoDir, 'src/orders.rs'),
        [
          'pub fn validate_order(total_cents: u64) -> bool {',
          '    total_cents > 0',
          '}',
          '',
          'pub fn submit_order(total_cents: u64) -> bool {',
          '    let _sql = "INSERT INTO orders (id) VALUES (1)";',
          '    validate_order(total_cents)',
          '}',
          '',
        ].join('\n'),
      );
      fs.writeFileSync(
        path.join(tempRepoDir, 'migrations/001.sql'),
        'CREATE TABLE orders (\n    id BIGINT PRIMARY KEY\n);\n',
      );

      execFileSync('git', ['init', '-b', 'main'], { cwd: tempRepoDir, stdio: 'pipe' });
      execFileSync('git', ['config', 'user.name', 'Grafr Test'], {
        cwd: tempRepoDir,
        stdio: 'pipe',
      });
      execFileSync('git', ['config', 'user.email', 'test@localhost'], {
        cwd: tempRepoDir,
        stdio: 'pipe',
      });
      execFileSync('git', ['add', '.'], { cwd: tempRepoDir, stdio: 'pipe' });
      execFileSync('git', ['commit', '-m', 'chore: initial polyglot repo'], {
        cwd: tempRepoDir,
        stdio: 'pipe',
      });

      execFileSync(binPath, ['init'], {
        cwd: tempRepoDir,
        env: {
          ...process.env,
          GRAFR_PREFERRED_PORT: '0',
        },
        stdio: 'pipe',
      });

      const daemonMeta = JSON.parse(
        fs.readFileSync(path.join(tempRepoDir, '.grafr/daemon.json'), 'utf8'),
      ) as { port: number; token: string };
      expect(daemonMeta.port).toBeGreaterThan(0);
      expect(daemonMeta.token.length).toBeGreaterThan(10);

      // Bridge jsdom relative `/api/v1/*` and `WS /api/v1/events` directly to the live
      // `127.0.0.1:<port>` daemon with real cookies and Origin validation (zero mocked responses).
      const cookieJar = new Map<string, string>();
      const realFetch = originalFetch.bind(globalThis);
      globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
        const raw = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        const parsed = new URL(raw, `http://127.0.0.1:${daemonMeta.port}`);
        const target = `http://127.0.0.1:${daemonMeta.port}${parsed.pathname}${parsed.search}`;
        const headers = new Headers(init?.headers);
        headers.set('Origin', `http://127.0.0.1:${daemonMeta.port}`);
        if (cookieJar.size > 0) {
          headers.set(
            'Cookie',
            Array.from(cookieJar.entries())
              .map(([k, v]) => `${k}=${v}`)
              .join('; '),
          );
        }
        const response = await realFetch(target, { ...init, headers });
        const setCookies = response.headers.getSetCookie?.() ?? [];
        for (const sc of setCookies) {
          const nv = sc.split(';', 1)[0] ?? '';
          const eq = nv.indexOf('=');
          if (eq > 0) {
            const name = nv.slice(0, eq).trim();
            const val = nv.slice(eq + 1).trim();
            if (!val || sc.toLowerCase().includes('max-age=0')) {
              cookieJar.delete(name);
            } else {
              cookieJar.set(name, val);
            }
          }
        }
        return response;
      }) as typeof fetch;

      globalThis.WebSocket = makeLiveWebSocketClass(
        daemonMeta.port,
        cookieJar,
      ) as unknown as typeof WebSocket;

      window.history.replaceState(null, '', `/?mode=architect#token=${daemonMeta.token}`);

      const user = userEvent.setup();
      render(
        <div style={{ width: 1280, height: 800 }}>
          <StudioApp />
        </div>,
      );

      // 1. Live `#token=...` exchanges into an HttpOnly cookie session, scrubs `#token`,
      // and opens a real RFC 6455 WebSocket to `/api/v1/events`.
      await screen.findByTestId('studio-authenticated', {}, { timeout: 10_000 });
      expect(window.location.hash).toBe('');
      expect(cookieJar.get('grafr_session')).toBe(daemonMeta.token);

      await waitFor(() => {
        const wsPill = document.querySelector('.ws-status');
        expect(wsPill?.getAttribute('data-ws-connected')).toBe('true');
      });

      // 2. Three-level hierarchical C4 drill-down across real indexed entities (<150 visible items).
      const srcCluster = await screen.findByTestId(
        'c4-node-urn:grafr:cluster:unmapped:src',
        {},
        { timeout: 10_000 },
      );
      await user.click(within(srcCluster).getByRole('button', { name: 'Drill Down' }));

      const ordersModule = await screen.findByTestId(
        'c4-node-urn:grafr:entity:src/orders.rs',
        {},
        { timeout: 10_000 },
      );
      await user.click(within(ordersModule).getByRole('button', { name: 'Drill Down' }));

      await screen.findByTestId(
        'c4-node-urn:grafr:entity:src/orders.rs#submit_order',
        {},
        { timeout: 10_000 },
      );
      const itemCount = Number(
        screen.getByTestId('visible-items-counter').getAttribute('data-visible-total'),
      );
      expect(itemCount).toBeGreaterThan(0);
      expect(itemCount).toBeLessThan(150);

      // 3. Author a Change Plan operation through the live daemon and assert atomic `.grafr/desired.trig`
      // write-through on disk + live `plan_updated` WebSocket event delivery.
      await user.click(screen.getByRole('button', { name: /^Change Plan/ }));
      const planDrawer = await screen.findByTestId('change-plan-drawer');
      await user.type(within(planDrawer).getByLabelText('Repo Path'), 'src/audit.rs');
      await user.type(within(planDrawer).getByLabelText('Qualified Name'), 'record_audit');
      await user.click(within(planDrawer).getByRole('button', { name: 'Add RequireEntity' }));

      await waitFor(() => {
        const desiredPath = path.join(tempRepoDir!, '.grafr/desired.trig');
        expect(fs.existsSync(desiredPath)).toBe(true);
        const desiredTrig = fs.readFileSync(desiredPath, 'utf8');
        expect(desiredTrig).toContain('record_audit');
        expect(desiredTrig).not.toContain('_:');
      });

      await waitFor(() => {
        const wsPill = document.querySelector('.ws-status');
        expect(wsPill?.textContent).toContain('plan_updated');
      });

      // 4. Activate a built-in one-click SHACL template against the live daemon.
      await user.click(screen.getByRole('button', { name: 'SHACL & Verify' }));
      const shapesDrawer = await screen.findByTestId('shacl-shapes-drawer');
      await user.click(
        within(shapesDrawer).getByRole('button', { name: 'Enable no-circular-modules' }),
      );
      await waitFor(() => {
        expect(within(shapesDrawer).getByText(/NoCircularModulesShape/)).toBeInTheDocument();
      });

      // 5. Execute a live SPARQL query in the workbench and verify matched nodes highlight on canvas.
      await user.click(screen.getByRole('button', { name: 'SPARQL Workbench' }));
      const sparqlDrawer = await screen.findByTestId('sparql-workbench-drawer');
      const queryBox = within(sparqlDrawer).getByLabelText(
        'SPARQL 1.1 Query or Confirmed Update',
      );
      fireEvent.change(queryBox, {
        target: {
          value: [
            'PREFIX gr: <https://grafr.dev/ontology/core#>',
            'SELECT ?ent WHERE {',
            '  GRAPH <urn:grafr:graph:actual> {',
            '    ?ent a gr:Callable .',
            '  }',
            '}',
            'ORDER BY ?ent',
          ].join('\n'),
        },
      });
      await user.click(within(sparqlDrawer).getByRole('button', { name: 'Execute SPARQL' }));

      await waitFor(() => {
        const submitNode = screen.getByTestId(
          'c4-node-urn:grafr:entity:src/orders.rs#submit_order',
        );
        expect(submitNode.getAttribute('data-sparql-highlighted')).toBe('true');
      });
    },
    30_000,
  );

  it(
    'launches in default Explorer Mode against a live daemon for global search, plain-English inspector, flow/impact/code peek, micro change request, and agent handoff brief',
    async () => {
      const binPath = grafrBinPath ?? resolveGrafrBinary();
      grafrBinPath = binPath;
      tempRepoDir = fs.mkdtempSync(path.join(os.tmpdir(), 'grafr-live-explorer-'));

      fs.mkdirSync(path.join(tempRepoDir, 'src'), { recursive: true });
      fs.mkdirSync(path.join(tempRepoDir, 'migrations'), { recursive: true });

      fs.writeFileSync(
        path.join(tempRepoDir, 'Cargo.toml'),
        '[package]\nname = "live-explorer-demo"\nversion = "0.1.0"\nedition = "2024"\n',
      );
      fs.writeFileSync(path.join(tempRepoDir, 'src/lib.rs'), 'pub mod orders;\n');
      fs.writeFileSync(
        path.join(tempRepoDir, 'src/orders.rs'),
        [
          'pub fn validate_order(total_cents: u64) -> bool {',
          '    total_cents > 0',
          '}',
          '',
          '/// Submits a validated order to the orders table.',
          'pub fn submit_order(total_cents: u64) -> bool {',
          '    let _sql = "INSERT INTO orders (id) VALUES (1)";',
          '    validate_order(total_cents)',
          '}',
          '',
        ].join('\n'),
      );
      fs.writeFileSync(
        path.join(tempRepoDir, 'migrations/001.sql'),
        'CREATE TABLE orders (\n    id BIGINT PRIMARY KEY\n);\n',
      );

      execFileSync('git', ['init', '-b', 'main'], { cwd: tempRepoDir, stdio: 'pipe' });
      execFileSync('git', ['config', 'user.name', 'Grafr Test'], {
        cwd: tempRepoDir,
        stdio: 'pipe',
      });
      execFileSync('git', ['config', 'user.email', 'test@localhost'], {
        cwd: tempRepoDir,
        stdio: 'pipe',
      });
      execFileSync('git', ['add', '.'], { cwd: tempRepoDir, stdio: 'pipe' });
      execFileSync('git', ['commit', '-m', 'chore: initial repo'], {
        cwd: tempRepoDir,
        stdio: 'pipe',
      });

      execFileSync(binPath, ['init'], {
        cwd: tempRepoDir,
        env: { ...process.env, GRAFR_PREFERRED_PORT: '0' },
        stdio: 'pipe',
      });

      const daemonMeta = JSON.parse(
        fs.readFileSync(path.join(tempRepoDir, '.grafr/daemon.json'), 'utf8'),
      ) as { port: number; token: string };

      const cookieJar = new Map<string, string>();
      const realFetch = originalFetch.bind(globalThis);
      globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
        const raw =
          typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
        const parsed = new URL(raw, `http://127.0.0.1:${daemonMeta.port}`);
        const target = `http://127.0.0.1:${daemonMeta.port}${parsed.pathname}${parsed.search}`;
        const headers = new Headers(init?.headers);
        headers.set('Origin', `http://127.0.0.1:${daemonMeta.port}`);
        if (cookieJar.size > 0) {
          headers.set(
            'Cookie',
            Array.from(cookieJar.entries())
              .map(([k, v]) => `${k}=${v}`)
              .join('; '),
          );
        }
        const response = await realFetch(target, { ...init, headers });
        const setCookies = response.headers.getSetCookie?.() ?? [];
        for (const sc of setCookies) {
          const nv = sc.split(';', 1)[0] ?? '';
          const eq = nv.indexOf('=');
          if (eq > 0) {
            const name = nv.slice(0, eq).trim();
            const val = nv.slice(eq + 1).trim();
            if (!val || sc.toLowerCase().includes('max-age=0')) {
              cookieJar.delete(name);
            } else {
              cookieJar.set(name, val);
            }
          }
        }
        return response;
      }) as typeof fetch;

      globalThis.WebSocket = makeLiveWebSocketClass(
        daemonMeta.port,
        cookieJar,
      ) as unknown as typeof WebSocket;

      window.history.replaceState(null, '', `/#token=${daemonMeta.token}`);

      const user = userEvent.setup();
      render(
        <div style={{ width: 1280, height: 800 }}>
          <StudioApp />
        </div>,
      );

      // 1. Boots into Explorer Mode by default.
      await screen.findByTestId('studio-authenticated', {}, { timeout: 10_000 });
      expect(screen.getByTestId('mode-toggle-explorer').getAttribute('aria-pressed')).toBe('true');

      // 2. Search for `submit_order` via GlobalSearchBar.
      const searchInput = await screen.findByTestId('global-search-input');
      await user.type(searchInput, 'submit_order');
      const dropdown = await screen.findByTestId('global-search-results', {}, { timeout: 10_000 });
      const option = await within(dropdown).findByRole('option', { name: /Submit Order/i });
      await user.click(option);

      // 3. Plain-English summary in ExplorerInspector.
      const inspector = await screen.findByTestId('explorer-inspector', {}, { timeout: 10_000 });
      expect(
        await within(inspector).findByText(/Submits a validated order to the orders table\./),
      ).toBeInTheDocument();

      // 4. Open Flow Trace & Blast Radius tabs.
      await user.click(within(inspector).getByRole('tab', { name: 'Flow Trace' }));
      expect(
        await within(inspector).findByText(/What This Calls \(Downstream\)/, {}, { timeout: 10_000 }),
      ).toBeInTheDocument();

      await user.click(within(inspector).getByRole('tab', { name: 'Blast Radius' }));
      expect(
        await within(inspector).findByText(/Risk/i, {}, { timeout: 10_000 }),
      ).toBeInTheDocument();

      // 5. Expand Code Peek and verify real Rust lines from `src/orders.rs`.
      await user.click(within(inspector).getByRole('tab', { name: 'Code Peek' }));
      const snippet = await within(inspector).findByTestId(
        'code-peek-snippet',
        {},
        { timeout: 10_000 },
      );
      expect(snippet.textContent).toContain('pub fn submit_order');
      expect(snippet.textContent).toContain('validate_order(total_cents)');

      // 6. Author a micro function-scoped Change Request without typing any IRI.
      await user.click(within(inspector).getByRole('tab', { name: 'Overview' }));
      await user.click(within(inspector).getByRole('button', { name: 'Request Change Here' }));
      const composer = await screen.findByTestId('change-request-composer', {}, { timeout: 10_000 });
      expect(composer.textContent).toContain('Micro Scope');

      const promptText = 'Reject orders when total cents exceeds the maximum allowed limit.';
      await user.type(within(composer).getByLabelText('What should change?'), promptText);
      await user.click(within(composer).getByRole('button', { name: 'Add Behavior Change' }));

      await waitFor(() => {
        const desiredPath = path.join(tempRepoDir!, '.grafr/desired.trig');
        expect(fs.existsSync(desiredPath)).toBe(true);
        const desiredTrig = fs.readFileSync(desiredPath, 'utf8');
        expect(desiredTrig).toContain(promptText);
        expect(desiredTrig).not.toContain('_:');
      });

      // 7. Verify live Agent Reconciliation Brief loads in the composer.
      const briefSection = await within(composer).findByTestId(
        'agent-handoff-section',
        {},
        { timeout: 10_000 },
      );
      const briefPre = within(briefSection).getByTestId('plan-brief-agent-prompt');
      expect(briefPre.textContent).toContain('get_reconciliation_plan');
      expect(briefPre.textContent).toContain('verify_changes');
      expect(briefPre.textContent).toContain(promptText);
    },
    30_000,
  );
});
