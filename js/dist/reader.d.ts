export type Analyser = 'identifier' | 'simple' | 'unicode' | 'unicode-full' | 'identifier-1' | 'simple-1' | 'simple-2' | 'simple-2-full';
export type Fusion = 'rrf' | 'weighted-rrf' | 'sum' | 'max' | 'rrf-v1' | 'weighted-rrf-v1' | 'sum-v1' | 'max-v1';
export interface Match {
  readonly analyser: Analyser;
  readonly terms: readonly (string | readonly string[])[];
}
export interface Range { term: string; start: number; end: number }
export interface Segment { text: string; mark: boolean }
export type SnippetStrategy = 'first' | 'coverage' | 'density' |
  ((matches: Range[], text: string) => number);
export interface SnippetOptions {
  analyser?: Analyser;
  radius?: number;
  max?: number;
  snippetStrategy?: SnippetStrategy;
}
export interface TextTools {
  analyse(text: string, analyser?: Analyser): string[];
  highlight(text: string, query: string | Match, analyser?: Analyser): Segment[];
  snippet(text: string, query: string | Match, options?: SnippetOptions): Segment[];
  countMatches(text: string, query: string | Match, analyser?: Analyser): number;
  matchRanges(text: string, query: string | Match, analyser?: Analyser): Range[];
  matchedTerms(text: string, query: string | Match, analyser?: Analyser): string[];
}
export function loadTextTools(options?: {analyser?: Analyser}): Promise<TextTools>;

export interface Candidate { readonly id: string; readonly score: number }
export interface Hit extends Candidate {
  title: string;
  url: string;
  excerpt: string;
  text: string | null;
  meta: Record<string,string>;
  match: Match;
}
export interface Context { readonly query: string; readonly plan: string }
export type Resource = {kind: 'manifest' | 'shard' | 'fragment' | 'passage'} |
  {kind: 'engine'; engine: string};
export interface Hooks {
  onQueryStart?(event: Record<string, never>): void;
  onQueryEnd?(event: {status:'success'|'aborted'|'error'; count:number; durationMs:number}): void;
  onLoad?(event: Resource): void;
  onCacheHit?(event: Resource): void;
  onSourceError?(event: {source:string}): void;
}
export interface Features { required?: string[]; optional?: string[] }
export interface Plan { engines: string[]; fusion?: Fusion; weights?: number[] }
export interface Engine extends Features { type: string; ranking: string }
export interface Description extends Required<Features> {
  equality:string[];
  version: 1 | 2 | 3;
  analyser: Analyser;
  plan: string;
  plans: Record<string,Plan>;
  engines: Record<string,Engine>;
}
export interface Projection extends Features {
  v: 1; analyzer: Analyser; docCount: number; avgdl: number;
  bm25: {k1:number; b:number};
  docs: Record<string,{len:number; frag:string}>;
  shards: {lo:string; hi:string; file:string}[];
  trigrams?: Projection['shards'];
}
export type EngineSpec = Engine & Record<string,unknown>;
export interface CompactManifest extends Features {
  v: 3; analyzer: 'identifier' | 'simple' | 'unicode' | 'unicode-full';
  documents:string[]; fragments:string[] | string;
  projections:{lengths:number[] | string; avgdl:number; shards:Projection['shards']; trigrams:Projection['shards']}[];
  equality?:Record<string,Record<string,string>>;
  engines:Record<string,EngineSpec>; plans:Record<string,Plan>;
}
export type PageTree = {file: string; height: number} | null;
export interface PagedProjection {
  terms: PageTree; grams: PageTree;
}
export interface PagedManifest extends Features {
  v: 4; analyzer: Analyser; docCount: number; avgdl: number;
  bm25: Projection['bm25']; pages: PagedProjection & {documents: PageTree};
}
export interface PagedCollectionManifest extends Features {
  v: 5; analyzer: CompactManifest['analyzer']; docCount: number;
  documents: PageTree;
  projections: (PagedProjection & {avgdl: number})[];
  engines: Record<string,EngineSpec>; plans: Record<string,Plan>;
}
export type Manifest = CompactManifest | PagedManifest | PagedCollectionManifest | Projection | (Features & {
  equality?:Record<string,Record<string,string>>;
  v: 2; analyzer: Analyser; engines: Record<string,EngineSpec>; plans: Record<string,Plan>;
});
export interface EngineReader {
  equality?:boolean;
  rank(query:string, signal:AbortSignal, analysis?:Map<string,string[]>, accepts?:(id:string)=>boolean): Promise<{
    manifest:Projection; ranked:[string,number][]; plan:unknown;
  }>;
  cards(manifest:Projection, rows:[string,number][], limit:number, signal:AbortSignal, plan:unknown): Promise<Hit[]>;
  prefetch(query:string, signal:AbortSignal): Promise<void>;
}
export interface EngineLoader {
  (): Promise<EngineModule> | EngineModule;
  ranking: string;
  indexes(spec: EngineSpec): Projection[];
}
export interface EngineModule {
  installUnicode(scan: Function): void;
  create(spec: EngineSpec | {index:Projection}, context: {
    base:string; request(url:string, signal:AbortSignal):Promise<Response>;
  }): EngineReader;
}
export const engines: Record<string,EngineLoader>;
export type ReaderOptions<Extra extends object = {}> = (
  {base:string; manifest?:string} | {url:string} | {discover:string}
) & {
  siteURL?:string;
  timeoutMs?:number;
  plan?:string;
  fetch?:(url:string, init?:RequestInit)=>Promise<Response>;
  engines?:Record<string,EngineLoader>;
  hooks?:Hooks;
  snippetStrategy?:SnippetStrategy;
  filter?:(hit:Candidate, context:Context)=>boolean;
  rerank?:(hit:Candidate, context:Context)=>number;
  transform?:(hit:Hit, context:Context)=>Extra;
};
export interface QueryOptions {signal?:AbortSignal; plan?:string; equality?:Readonly<Record<string,string>>}
export interface QueryReader<T = Hit> {
  query(query:string, limit?:number, options?:QueryOptions): Promise<T[]>;
}
export interface Reader<T = Hit> extends QueryReader<T> {
  rank(query:string, limit?:number, options?:QueryOptions): Promise<Candidate[]>;
  hydrate(hits:readonly Candidate[], options?:{signal?:AbortSignal}): Promise<T[]>;
  prefetch(query:string, options?:Omit<QueryOptions,'equality'>): Promise<void>;
  loadManifest(): Promise<Manifest>;
  describe(): Promise<Description>;
  clearCache(): void;
  refresh(): Promise<Manifest>;
  dispose(): void;
}
export type Enriched<T> = Hit & Omit<T,keyof Hit>;
export function createReader<T extends object = {}>(options:ReaderOptions<T>): Reader<Enriched<T>>;
export interface MultiReader<T> extends QueryReader<T & {source:string}> {
  queryWithStatus(query:string, limit?:number, options?:QueryOptions): Promise<{
    results:(T & {source:string})[]; unavailable:string[];
  }>;
}
export function createMultiReader<T>(sources:{name:string; reader:QueryReader<T>}[], options?:{hooks?:Hooks}): MultiReader<T>;
export function createHybridReader<T>(readers:{lexical:QueryReader<T>; semantic:QueryReader<T>; hooks?:Hooks}): QueryReader<T & {score:number}>;
export interface Collection {
  source:string; fusion:Fusion;
  inputs:{engine:string; weight:number; ranked:Candidate[]}[];
}
export interface ComposedHit extends Candidate {
  source:string;
  contributions:{engine:string; rank:number; value:number}[];
}
export function compose(collections:Collection[], limit?:number): Promise<ComposedHit[]>;
