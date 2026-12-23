import { useCallback, useEffect, useState, type DependencyList } from "react";

export interface AsyncState<T> {
  loading: boolean;
  data: T | null;
  error: unknown;
}

export function useAsync<T>(loader: () => Promise<T>, deps: DependencyList) {
  const [state, setState] = useState<AsyncState<T>>({
    loading: true,
    data: null,
    error: null,
  });
  const [nonce, setNonce] = useState(0);

  useEffect(() => {
    let active = true;
    setState({ loading: true, data: null, error: null });
    loader()
      .then((data) => {
        if (active) {
          setState({ loading: false, data, error: null });
        }
      })
      .catch((error: unknown) => {
        if (active) {
          setState({ loading: false, data: null, error });
        }
      });
    return () => {
      active = false;
    };
    // The caller supplies the dependency list that identifies the request.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, nonce]);

  const reload = useCallback(() => {
    setNonce((value) => value + 1);
  }, []);

  return { ...state, reload };
}
