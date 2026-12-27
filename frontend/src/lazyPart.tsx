import { Component, Suspense, lazy, type ComponentType, type ReactNode } from "react";
import { tr } from "./i18n";
import { Notice } from "./ui";

/** Whether the server has another build than this page: its start page no longer
 * names the script this page runs. False when the server can't be reached. */
async function newBuildOut(): Promise<boolean> {
  const running = document.querySelector<HTMLScriptElement>("script[type=module][src]")?.src.split("/").pop();
  try {
    const res = await fetch("./", { cache: "no-store" });
    return !!running && res.ok && !(await res.text()).includes(running);
  } catch {
    return false;
  }
}

/** Shows a message in place of a part that couldn't load. Without it React
 * removes the whole page. */
class PartBoundary extends Component<{ children: ReactNode }, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  render() {
    if (!this.state.failed) return this.props.children;
    return (
      <Notice tone="warn">
        {tr("This part of the page couldn't be shown. AirSlice may have been updated or restarted: reload the page to try again.")}
        <div>
          <button type="button" className="btn small" style={{ marginTop: 8 }} onClick={() => window.location.reload()}>
            {tr("Reload the page")}
          </button>
        </div>
      </Notice>
    );
  }
}

/** A component in a file of its own, loaded when it's first shown. An update of
 * AirSlice removes the old build's files, so a page left open since before it
 * can't load them. `autoReload`: get the new build by itself then; only for
 * parts shown as the page opens, since a reload loses choices not yet sent. */
export function lazyPart<P extends object>(load: () => Promise<{ default: ComponentType<P> }>, fallback: () => ReactNode, autoReload = false) {
  const Part = lazy(() =>
    load().catch(async (e: unknown) => {
      if (autoReload && (await newBuildOut())) {
        window.location.reload();
        // Keep the fallback up until the page is gone.
        return new Promise<never>(() => undefined);
      }
      throw e;
    }),
  ) as unknown as ComponentType<P>;
  return function LazyPart(props: P) {
    return (
      <PartBoundary>
        <Suspense fallback={fallback()}>
          <Part {...props} />
        </Suspense>
      </PartBoundary>
    );
  };
}
