import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'
import { countryById } from '@/lib/data/countries'
import countries from '@/testing/fixtures/countries-overall.json'
import { API } from '@/testing/mocks/handlers'
import { server } from '@/testing/mocks/server'
import { renderRoute } from '@/testing/test-utils'

/** Serves the countries; records each request's board (and game, when not Portal 2). */
function serveCountries() {
  const boards: string[] = []
  server.use(
    http.get(`${API}/countries/stats`, ({ request }) => {
      const params = new URL(request.url).searchParams
      const board = params.get('board') ?? ''
      const game = params.get('game_id')
      boards.push(game ? `${game}:${board}` : board)
      return HttpResponse.json(board === 'coop' ? [] : countries)
    }),
  )
  return boards
}

describe('Countries', () => {
  it('lists countries with their players, points and best players, linking to their boards', async () => {
    serveCountries()
    await renderRoute('/stats/countries')
    const first = countryById(countries[0]!.country_id)!
    const table = await screen.findByRole('table', { name: 'Countries' })
    const link = within(table)
      .getAllByRole('link')
      .find((a) => a.getAttribute('href') === `/leaderboard/overall?country=${first.code}`)!
    expect(link).toHaveTextContent(first.name)
    const players = countries.reduce((n, c) => n + c.players, 0)
    expect(
      screen.getByText(`${players} ranked players across 4 countries. Set yours in`, { exact: false }),
    ).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Settings' })).toHaveAttribute('href', '/more/settings')
    const row = link.closest('[role=row]') as HTMLElement
    expect(within(row).getByRole('link', { name: 'Bexc' })).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Countries' })).toHaveAttribute('aria-current', 'page')
  })

  it('switches board (not kept in the address, as legacy)', async () => {
    const boards = serveCountries()
    const { router } = await renderRoute('/stats/countries')
    await screen.findByRole('table', { name: 'Countries' })
    await userEvent.click(screen.getByRole('radio', { name: 'Cooperative' }))
    expect(await screen.findByText('No countries yet.')).toBeInTheDocument()
    expect(screen.getByText(/No one has set a country yet/)).toBeInTheDocument()
    await waitFor(() => expect(boards).toEqual(['overall', 'coop']))
    expect(router.state.location.search).toEqual({})
  })

  it("shows the picked game's countries, boards and leaderboards", async () => {
    const boards = serveCountries()
    await renderRoute('/stats/countries?game=mel')
    const table = await screen.findByRole('table', { name: 'Countries' })
    const first = countryById(countries[0]!.country_id)!
    expect(
      within(table)
        .getAllByRole('link')
        .some((a) => a.getAttribute('href') === `/leaderboard/mel/overall?country=${first.code}`),
    ).toBe(true)
    // Mel's own boards: no Portal 2 singleplayer / co-op.
    const tabs = screen.getAllByRole('radio').map((r) => r.textContent)
    expect(tabs[0]).toBe('Overall')
    expect(tabs).toHaveLength(3)
    expect(screen.queryByRole('radio', { name: 'Cooperative' })).not.toBeInTheDocument()
    await userEvent.click(screen.getAllByRole('radio')[1]!)
    await waitFor(() => expect(boards).toEqual(['2:overall', '2:story']))
  })
})
