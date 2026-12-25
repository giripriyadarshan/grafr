import {
  Background,
  Controls,
  MiniMap,
  ReactFlow,
  type Connection,
  type Edge,
  type Node,
  type NodeTypes,
  type OnNodesChange,
  type ReactFlowInstance,
} from '@xyflow/react';
import { memo } from 'react';
import type { C4EdgeData, C4NodeData } from '../layout';
import { C4NodeCard } from './C4NodeCard';

const NODE_TYPES: NodeTypes = {
  c4Node: C4NodeCard,
};

const ONLY_RENDER_VISIBLE = !import.meta.env?.VITEST;

interface StudioCanvasProps {
  nodes: Array<Node<C4NodeData, 'c4Node'>>;
  edges: Array<Edge<C4EdgeData>>;
  loading?: boolean;
  onInit: (instance: ReactFlowInstance<Node<C4NodeData, 'c4Node'>, Edge<C4EdgeData>>) => void;
  onNodesChange: OnNodesChange<Node<C4NodeData, 'c4Node'>>;
  onNodeClick: (_e: React.MouseEvent, node: Node<C4NodeData, 'c4Node'>) => void;
  onEdgeClick: (_e: React.MouseEvent, edge: Edge<C4EdgeData>) => void;
  onConnect: (conn: Connection) => void;
}

export const StudioCanvas = memo(function StudioCanvas({
  nodes,
  edges,
  loading = false,
  onInit,
  onNodesChange,
  onNodeClick,
  onEdgeClick,
  onConnect,
}: StudioCanvasProps) {
  return (
    <div className="studio-canvas-pane" data-testid="c4-canvas-pane">
      {loading && (
        <div
          className="canvas-loading-bar"
          role="progressbar"
          aria-label="Updating graph"
        />
      )}
      <ReactFlow
        nodes={nodes}
        edges={edges}
        nodeTypes={NODE_TYPES}
        className="dark"
        fitView
        onlyRenderVisibleElements={ONLY_RENDER_VISIBLE}
        zoomOnDoubleClick={false}
        onInit={onInit}
        onNodesChange={onNodesChange}
        onNodeClick={onNodeClick}
        onEdgeClick={onEdgeClick}
        onConnect={onConnect}
      >
        <Background />
        <MiniMap pannable zoomable nodeColor="#334155" maskColor="rgba(11, 17, 32, 0.72)" />
        <Controls />
      </ReactFlow>
    </div>
  );
});
