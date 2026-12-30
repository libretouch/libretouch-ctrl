/** A square picture, as an address for an image. */
export const svg = (body: string) =>
  `data:image/svg+xml,${encodeURIComponent(
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 300" width="600" height="600">${body}</svg>`,
  )}`;

export const range = (count: number) => [...Array(count).keys()];
