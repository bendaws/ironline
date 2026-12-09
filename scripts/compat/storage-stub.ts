import * as fs from 'fs';
const FILE = process.env.COMPAT_STATE!;
const m = new Map<string, string>(fs.existsSync(FILE) ? Object.entries(JSON.parse(fs.readFileSync(FILE, 'utf8'))) : []);
const save = () => fs.writeFileSync(FILE, JSON.stringify(Object.fromEntries(m)));
export const secureStore = {
  async initialize() {}, async whenDurable() { save(); },
  get: (k: string) => m.get(k) ?? null, set: (k: string, v: string) => { m.set(k, v); save(); },
  setDeferred: (k: string, v: string) => { m.set(k, v); save(); }, setMany: (o: Record<string,string>) => { for (const [k,v] of Object.entries(o)) m.set(k,v); save(); },
  delete: (k: string) => { m.delete(k); save(); }, deleteDeferred: (k: string) => { m.delete(k); save(); },
  keys: () => [...m.keys()], keysWithPrefix: (p: string) => [...m.keys()].filter(k => k.startsWith(p)),
  batch: <T>(f: () => T) => { const r = f(); save(); return r; },
};
