// expo-router/testing-library adds these matchers at run time without declaring them.
declare global {
  namespace jest {
    interface Matchers<R> {
      toHavePathname(pathname: string): R;
      toHaveSearchParams(params: Record<string, string | string[]>): R;
    }
  }
}

export {};
