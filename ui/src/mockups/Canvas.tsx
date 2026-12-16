import {
  Background,
  BaseEdge,
  EdgeLabelRenderer,
  Handle,
  Position,
  ReactFlow,
  getBezierPath,
  type Edge,
  type EdgeProps,
  type Node,
  type NodeProps,
} from "@xyflow/react";
import "@xyflow/react/dist/base.css";

import type { DiffStatus, Overlay } from "../design/shade";
import { EdgeGlyph, NodeCard, edgeStroke } from "./NodeCard";
import { NODE_SIZE } from "./fixture";
import type { MockNode } from "./types";

export type CardData = {
  mock: MockNode;
  diffOn: boolean;
  overlays: Overlay[];
  ticketKey?: string;
  step?: number;
  onSelect: (id: string) => void;
  onDrill: (id: string) => void;
};
type CardNode = Node<CardData, "card" | "frame">;

export type LineData = {
  diff: DiffStatus;
  guessed: boolean;
  diffOn: boolean;
  flow?: boolean;
  dimmed?: boolean;
  text?: string;
};
type LineEdge = Edge<LineData, "line">;

function CardNodeView({ data }: NodeProps<CardNode>) {
  const m = data.mock;
  return (
    <>
      <Handle type="target" position={Position.Left} className="opacity-0" isConnectable={false} />
      <NodeCard
        label={m.label}
        kind={m.kind}
        diff={m.diff}
        diffOn={data.diffOn}
        overlays={data.overlays}
        renamedFrom={m.renamedFrom}
        ticketKey={data.ticketKey}
        step={data.step}
        childChanges={m.childChanges}
        frame={m.width !== undefined}
        onClick={() => data.onSelect(m.id)}
        onDoubleClick={() => data.onDrill(m.id)}
      />
      <Handle type="source" position={Position.Right} className="opacity-0" isConnectable={false} />
    </>
  );
}

function LineEdgeView(props: EdgeProps<LineEdge>) {
  const { data } = props;
  const [path, x, y] = getBezierPath(props);
  const d = data ?? { diff: "existing", guessed: false, diffOn: false };
  const showGlyph = d.diffOn && d.diff !== "existing";
  return (
    <>
      <BaseEdge path={path} style={edgeStroke(d)} />
      {(showGlyph || d.text) && (
        <EdgeLabelRenderer>
          <div
            className="nodrag nopan absolute flex items-center gap-1"
            style={{
              transform: `translate(-50%, -50%) translate(${x}px, ${y}px)`,
              opacity: d.dimmed ? "var(--al-dim)" : undefined,
            }}
          >
            {showGlyph && <EdgeGlyph diff={d.diff} />}
            {d.text && (
              <span
                className={`rounded-sm px-1 text-xs ${d.flow ? "bg-flow font-semibold text-surface" : "bg-canvas text-fg-muted"}`}
              >
                {d.text}
              </span>
            )}
          </div>
        </EdgeLabelRenderer>
      )}
    </>
  );
}

const nodeTypes = { card: CardNodeView, frame: CardNodeView };
const edgeTypes = { line: LineEdgeView };

export interface CanvasNode {
  mock: MockNode;
  hidden: boolean;
  overlays: Overlay[];
  ticketKey?: string;
  step?: number;
}

export interface CanvasEdge {
  id: string;
  from: string;
  to: string;
  hidden: boolean;
  data: LineData;
}

export function Canvas({
  nodes,
  edges,
  diffOn,
  onSelect,
  onDrill,
  onReady,
}: {
  nodes: CanvasNode[];
  edges: CanvasEdge[];
  diffOn: boolean;
  onSelect: (id: string) => void;
  onDrill: (id: string) => void;
  onReady: () => void;
}) {
  const rfNodes: CardNode[] = nodes.map(({ mock, hidden, overlays, ticketKey, step }) => {
    const isFrame = mock.width !== undefined;
    const width = mock.width ?? (mock.kind === "method" ? NODE_SIZE.methodWidth : NODE_SIZE.width);
    const height = mock.height ?? NODE_SIZE.height;
    return {
      id: mock.id,
      type: isFrame ? "frame" : "card",
      position: { x: mock.x, y: mock.y },
      parentId: mock.parent,
      extent: mock.parent ? "parent" : undefined,
      hidden,
      width,
      height,
      // With selecting, dragging and connecting off, xyflow drops pointer events on nodes.
      style: { width, height, pointerEvents: "all" as const },
      zIndex: isFrame ? 0 : 3,
      data: { mock, diffOn, overlays, ticketKey, step, onSelect, onDrill },
    };
  });
  const rfEdges: LineEdge[] = edges.map((e) => ({
    id: e.id,
    source: e.from,
    target: e.to,
    type: "line",
    hidden: e.hidden,
    className: e.data.guessed ? "al-guessed" : "al-resolved",
    zIndex: 2,
    data: e.data,
  }));
  return (
    <ReactFlow
      nodes={rfNodes}
      edges={rfEdges}
      nodeTypes={nodeTypes}
      edgeTypes={edgeTypes}
      nodesDraggable={false}
      nodesConnectable={false}
      elementsSelectable={false}
      // The cards are the tab stops; edges have no keyboard action.
      nodesFocusable={false}
      edgesFocusable={false}
      fitView
      fitViewOptions={{ padding: "40px" }}
      zoomOnDoubleClick={false}
      minZoom={0.2}
      onInit={() => requestAnimationFrame(() => requestAnimationFrame(onReady))}
    >
      <Background gap={24} color="var(--al-border)" />
    </ReactFlow>
  );
}
