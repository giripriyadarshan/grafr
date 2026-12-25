import ELK from 'elkjs/lib/elk.bundled.js';

export interface ElkWorkerRequest {
  id: number;
  graph: Parameters<InstanceType<typeof ELK>['layout']>[0];
}

export interface ElkWorkerSuccessResponse {
  id: number;
  positions: Array<[string, number, number]>;
}

export interface ElkWorkerErrorResponse {
  id: number;
  error: string;
}

export type ElkWorkerResponse = ElkWorkerSuccessResponse | ElkWorkerErrorResponse;

const workerScope = self as unknown as {
  onmessage: ((event: MessageEvent<ElkWorkerRequest>) => void) | null;
  postMessage: (message: ElkWorkerResponse) => void;
};

const elk = new ELK();

workerScope.onmessage = (event: MessageEvent<ElkWorkerRequest>) => {
  const { id, graph } = event.data;
  elk
    .layout(graph)
    .then((laidOut) => {
      const positions: Array<[string, number, number]> = (laidOut.children ?? []).map((child) => [
        child.id,
        child.x ?? 0,
        child.y ?? 0,
      ]);
      workerScope.postMessage({ id, positions });
    })
    .catch((err: unknown) => {
      workerScope.postMessage({
        id,
        error: err instanceof Error ? err.message : String(err),
      });
    });
};
