import { test, expect } from '@playwright/test';

test('sign in and search', async ({ page }) => {
  await page.goto('http://127.0.0.1:8099/');
  await page.getByLabel('User').fill('qa.user');
  await page.getByPlaceholder('Password').fill('not-a-real-password');
  await page.getByRole('button', { name: 'Sign in' }).click();
  await page.getByPlaceholder('Record ID').fill('REC-0043');
  await page.getByPlaceholder('Record ID').press('Enter');
  await page.getByRole('button', { name: 'Search' }).click();
  await expect(page.locator('#result .name')).toHaveText('Sample, Bruno');
  await expect(page.locator('#overlay')).toBeHidden();
  await expect(page.getByRole('row').nth(3)).toContainText('Closed');
  await expect(page.getByRole('row')).toHaveCount(501);
});
