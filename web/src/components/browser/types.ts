export interface BrowserViewport {
  width: number;
  height: number;
}

/** One named device the browser pane can simulate (see DeviceSwitcher). */
export interface BrowserDevice {
  id: string;
  name: string;
  width: number;
  height: number;
  fit?: boolean;
  deviceScaleFactor?: number;
  mobile?: boolean;
  hasTouch?: boolean;
  userAgent?: string;
}

export interface BrowserRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface BrowserParentLayout {
  display: string;
  flex_direction: string;
  gap: string;
  align_items: string;
  justify_content: string;
  sibling_index: number;
  sibling_count: number;
}

export interface BrowserElementInfo {
  tag: string;
  id: string | null;
  classes: string[];
  selector: string;
  dom_path: string;
  text: string;
  editable_text: string | null;
  role: string | null;
  aria_label: string | null;
  href: string | null;
  src: string | null;
  outer_html: string | null;
  rect: BrowserRect;
  viewport: BrowserViewport;
  styles: Record<string, string>;
  parent_layout: BrowserParentLayout | null;
  hidden: boolean;
}

export interface BrowserVisualChange {
  kind: 'move' | 'resize' | 'reorder' | 'style' | 'text' | 'visibility' | string;
  selector: string;
  dom_path?: string;
  summary: string;
  before?: Record<string, unknown>;
  after?: Record<string, unknown>;
}

export type BrowserEngine = 'native' | 'cdp';

export interface BrowserStatePayload {
  available: boolean;
  open: boolean;
  url: string;
  title: string;
  viewport: BrowserViewport;
  allow_public: boolean;
  changes_count: number;
  revision: number;
  nav_seq?: number;
  nav_action?: string | null;
  nav_url?: string | null;
  proxy_origin?: string | null;
  bridge_token?: string | null;
  is_local?: boolean;
}

export interface BrowserProxyOpenPayload {
  available: boolean;
  open: boolean;
  url: string;
  title: string;
  viewport: BrowserViewport;
  allow_public: boolean;
  changes_count: number;
  revision: number;
  proxy_origin: string;
  iframe_url: string;
  bridge_token: string;
  is_local: boolean;
}

export interface BrowserFramePayload {
  image: string;
  url: string;
  title: string;
  viewport: BrowserViewport;
  allow_public: boolean;
  open: boolean;
  changes_count: number;
  revision: number;
  element: BrowserElementInfo | null;
  changes: BrowserVisualChange[];
}

export interface BrowserCapturePayload {
  image: string | null;
  rect: BrowserRect;
  element: BrowserElementInfo | null;
  url: string;
  title: string;
  context_markdown: string;
}

export interface BrowserApplyPayload {
  image: string | null;
  url: string;
  title: string;
  changes: BrowserVisualChange[];
  context_markdown: string;
}

export interface BrowserPendingAttachment {
  id: string;
  image: string;
  contextMarkdown: string;
}

export type BrowserMode = 'browse' | 'capture-element' | 'capture-region' | 'edit';

export interface BrowserEditRequest {
  action: 'move' | 'resize' | 'reorder' | 'style' | 'text' | 'toggle_hide' | 'delete' | 'undo' | 'redo' | 'reset';
  selector?: string;
  dx?: number;
  dy?: number;
  width?: number;
  height?: number;
  delta?: number;
  prop?: string;
  value?: string;
  text?: string;
}
