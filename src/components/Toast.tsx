import { useEffect, useState } from "react";

type Item = { id: number; text: string; kind: "info" | "error" };
let push: ((i: Item) => void) | null = null;
let seq = 0;

export function toast(text: string, kind: "info" | "error" = "info") {
  push?.({ id: ++seq, text, kind });
}

export function Toaster() {
  const [items, setItems] = useState<Item[]>([]);
  useEffect(() => {
    push = (i) => {
      setItems((l) => [...l, i]);
      setTimeout(() => setItems((l) => l.filter((x) => x.id !== i.id)), i.kind === "error" ? 6000 : 2800);
    };
    return () => {
      push = null;
    };
  }, []);
  return (
    <div className="pointer-events-none fixed bottom-5 left-1/2 z-50 flex -translate-x-1/2 flex-col items-center gap-2">
      {items.map((i) => (
        <div
          key={i.id}
          className={`selectable pointer-events-auto max-w-md rounded-xl px-4 py-2.5 text-[13px] shadow-lg ring-1 ring-black/5 ${
            i.kind === "error" ? "bg-danger text-white" : "bg-text text-bg"
          }`}
        >
          {i.text}
        </div>
      ))}
    </div>
  );
}
